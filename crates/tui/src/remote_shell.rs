use crate::app::{Action, ActionSender};
use crate::hosts;
use crate::paths::Paths;
use crate::shell_flow::{IO_CHUNK_BYTES, ShellFlow};
use crate::terminal as shell;
use hl_mux::client::{InputDeliveryError, MuxClient, OutputSubscription};
use hl_mux::model::{PaneId, PaneStatus, SessionId, SessionInspection};
use hl_mux::wire::{Request, Response, SpawnRequest};
use sha2::Digest as _;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;

#[derive(Clone)]
pub(crate) enum ShellHost {
    Local,
    Remote(String),
}

impl ShellHost {
    fn describe(&self) -> String {
        match self {
            ShellHost::Local => "local mux".to_owned(),
            ShellHost::Remote(host) => host.clone(),
        }
    }
}

const LOCAL_SESSION_LABEL: &str = "hyperlattice-shell-local";

fn local_pane_label(cwd: Option<&std::path::Path>) -> String {
    match cwd {
        Some(cwd) => format!("tui-shell:{}", cwd.display()),
        None => "tui-shell:".to_owned(),
    }
}

fn claimed_local_panes() -> &'static std::sync::Mutex<HashSet<hl_mux::model::PaneId>> {
    static CLAIMED: std::sync::OnceLock<std::sync::Mutex<HashSet<hl_mux::model::PaneId>>> =
        std::sync::OnceLock::new();
    CLAIMED.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

fn reattach_scan_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const PING_MIN_TIMEOUT: Duration = Duration::from_secs(3);
const PING_MAX_TIMEOUT: Duration = Duration::from_secs(15);
const RESYNC_TIMEOUT: Duration = Duration::from_secs(10);
const INPUT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const RESYNC_PENDING_WIRE_BYTES: usize = 128 * 1024;
const ACTIVE_OUTPUT_PING_INTERVAL: Duration = Duration::from_secs(5);

fn adaptive_ping_timeout(round_trip: Duration) -> Duration {
    (round_trip * 3 + Duration::from_secs(1)).clamp(PING_MIN_TIMEOUT, PING_MAX_TIMEOUT)
}

fn adaptive_ping_interval(round_trip: Duration) -> Duration {
    (round_trip * 10 + Duration::from_millis(500))
        .clamp(Duration::from_secs(1), Duration::from_secs(5))
}

fn latency_update_needed(previous: Option<u32>, current: u32) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    let delta = previous.abs_diff(current);
    delta >= 5 && u64::from(delta) * 10 >= u64::from(previous)
}

fn remote_target_missing(error: &eyre::Report) -> bool {
    let text = error.to_string();
    text.contains("pane not found") || text.contains("session not found")
}

fn remote_attach_target_fatal(error: &eyre::Report) -> bool {
    let text = error.to_string();
    remote_target_missing(error)
        || text.contains("specify a session")
        || text.contains("pane target is ambiguous")
        || text.contains("invalid remote pane target")
}

#[derive(Debug)]
struct ExactPaneWatched;

impl std::fmt::Display for ExactPaneWatched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("exact pane is already attached elsewhere")
    }
}

impl std::error::Error for ExactPaneWatched {}

fn exact_pane_watched(error: &eyre::Report) -> bool {
    error.downcast_ref::<ExactPaneWatched>().is_some()
        || error
            .to_string()
            .contains("pane already has output subscribers")
}

fn parse_persisted_mux_identity(
    session: String,
    pane: String,
) -> Option<(SessionId, hl_mux::model::PaneId)> {
    let valid = |value: &str, prefix: &str| {
        value.len() <= 256
            && value
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.parse::<uuid::Uuid>().is_ok())
    };
    if !valid(&session, "session:") || !valid(&pane, "pane:") {
        return None;
    }
    Some((session.parse().ok()?, pane.parse().ok()?))
}

fn split_attach_host(host: &str) -> Option<(&str, &str)> {
    let (host, session) = host.split_once('@')?;
    (!host.is_empty() && !session.contains('@')).then_some((host, session))
}

fn endpoint_host(host: &str) -> &str {
    split_attach_host(host).map_or(host, |(host, _)| host)
}

#[derive(Clone)]
struct RemoteConnection {
    client: Arc<MuxClient>,
    session: SessionId,
    pane: hl_mux::model::PaneId,
}

struct RemoteSharedState {
    connection: Option<RemoteConnection>,
    input_live: bool,
    rows: u16,
    cols: u16,
    applied_size: Option<(u16, u16)>,
    closed: bool,
    kill_requested: bool,
}

pub(crate) struct RemoteShared {
    state: Mutex<RemoteSharedState>,
    changed: Condvar,
}

impl RemoteShared {
    fn new(rows: u16, cols: u16) -> Self {
        Self {
            state: Mutex::new(RemoteSharedState {
                connection: None,
                input_live: false,
                rows,
                cols,
                applied_size: None,
                closed: false,
                kill_requested: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn connection(&self) -> Option<RemoteConnection> {
        self.state.lock().unwrap().connection.clone()
    }

    fn wait_input_connection(&self) -> Option<RemoteConnection> {
        let mut state = self.state.lock().unwrap();
        while (state.connection.is_none() || !state.input_live) && !state.closed {
            state = self.changed.wait(state).unwrap();
        }
        if state.closed {
            None
        } else {
            state.connection.clone()
        }
    }

    fn mark_input_live(&self) {
        let mut state = self.state.lock().unwrap();
        state.input_live = true;
        drop(state);
        self.changed.notify_all();
    }

    fn set_connection(&self, connection: RemoteConnection) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.connection = Some(connection);
            state.input_live = false;
        }
        drop(state);
        self.changed.notify_all();
    }

    fn clear_connection(&self, client: &Arc<MuxClient>) {
        let mut state = self.state.lock().unwrap();
        if state
            .connection
            .as_ref()
            .is_some_and(|connection| Arc::ptr_eq(&connection.client, client))
        {
            state.connection = None;
            state.input_live = false;
        }
        drop(state);
        self.changed.notify_all();
    }

    fn resize(&self, rows: u16, cols: u16) -> bool {
        let mut state = self.state.lock().unwrap();
        if (state.rows, state.cols) != (rows, cols) {
            state.applied_size = None;
        }
        state.rows = rows;
        state.cols = cols;
        state.applied_size != Some((rows, cols))
    }

    fn applied_size(&self) -> Option<(u16, u16)> {
        self.state.lock().unwrap().applied_size
    }

    fn mark_size_applied_if_current(&self, rows: u16, cols: u16) {
        let mut state = self.state.lock().unwrap();
        if (state.rows, state.cols) == (rows, cols) {
            state.applied_size = Some((rows, cols));
        }
    }

    fn size(&self) -> (u16, u16) {
        let state = self.state.lock().unwrap();
        (state.rows, state.cols)
    }

    fn close(&self) -> Option<RemoteConnection> {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.input_live = false;
        let connection = state.connection.take();
        drop(state);
        self.changed.notify_all();
        connection
    }

    fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    fn request_kill(&self) {
        self.state.lock().unwrap().kill_requested = true;
    }

    fn kill_requested(&self) -> bool {
        self.state.lock().unwrap().kill_requested
    }
}

pub(crate) struct RemoteShell {
    pub input: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    pub input_queued: Arc<AtomicUsize>,
    shared: Arc<RemoteShared>,
    task: tokio::task::JoinHandle<()>,
    kill_on_close: bool,
    attached: bool,
}

impl RemoteShell {
    pub fn resize(&self, rows: u16, cols: u16) {
        if !self.shared.resize(rows, cols) {
            return;
        }
        if let Some(connection) = self.shared.connection() {
            let shared = Arc::clone(&self.shared);
            tokio::spawn(async move {
                if connection
                    .client
                    .request(Request::ResizePane {
                        pane: connection.pane.to_string(),
                        session: Some(connection.session.to_string()),
                        rows,
                        cols,
                    })
                    .await
                    .is_ok()
                {
                    shared.mark_size_applied_if_current(rows, cols);
                }
            });
        }
    }

    pub fn kill(&self) {
        if self.attached {
            return;
        }
        let Some(connection) = self.shared.connection() else {
            self.shared.request_kill();
            return;
        };
        claimed_local_panes()
            .lock()
            .unwrap()
            .remove(&connection.pane);
        tokio::spawn(async move {
            let _ = connection
                .client
                .request(Request::ClosePanes {
                    targets: vec![connection.pane.to_string()],
                    session: Some(connection.session.to_string()),
                })
                .await;
        });
    }

    pub fn close(&mut self) {
        let kill = self.kill_on_close;
        let connection = self.shared.close();
        if !self.shared.kill_requested() {
            self.task.abort();
        }
        if kill && let Some(connection) = connection {
            tokio::spawn(async move {
                let _ = connection
                    .client
                    .request(Request::ClosePanes {
                        targets: vec![connection.pane.to_string()],
                        session: Some(connection.session.to_string()),
                    })
                    .await;
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_remote_shell(
    pane: shell::PaneId,
    host: ShellHost,
    requirements: Vec<String>,
    cwd: Option<PathBuf>,
    mux_identity: Option<(String, String)>,
    rows: u16,
    cols: u16,
    scrollback: usize,
    actions: ActionSender,
    paths: Paths,
    queue_chunks: usize,
    flow: Arc<ShellFlow>,
) -> RemoteShell {
    let shared = Arc::new(RemoteShared::new(rows, cols));
    let (input, queued) = std::sync::mpsc::sync_channel::<Vec<u8>>(queue_chunks);
    let input_queued = Arc::new(AtomicUsize::new(0));
    let runtime = tokio::runtime::Handle::current();
    let input_shared = Arc::clone(&shared);
    let writer_queued = Arc::clone(&input_queued);
    std::thread::spawn(move || {
        while let Ok(first) = queued.recv() {
            writer_queued.fetch_sub(1, Ordering::Relaxed);
            let mut bytes = first;
            while bytes.len() < 16 * 1024 {
                match queued.try_recv() {
                    Ok(next) => {
                        writer_queued.fetch_sub(1, Ordering::Relaxed);
                        bytes.extend_from_slice(&next);
                    }
                    Err(_) => break,
                }
            }
            loop {
                let Some(connection) = input_shared.wait_input_connection() else {
                    return;
                };
                let client = Arc::clone(&connection.client);
                let result = runtime.block_on(connection.client.input_reliable(
                    &connection.pane,
                    &bytes,
                    INPUT_WRITE_TIMEOUT,
                ));
                let Err(error) = result else {
                    break;
                };
                match error.downcast_ref::<InputDeliveryError>() {
                    Some(InputDeliveryError::Rejected) => break,
                    Some(InputDeliveryError::Unacknowledged) => {
                        input_shared.clear_connection(&client);
                        break;
                    }
                    None => input_shared.clear_connection(&client),
                }
            }
        }
    });
    let attached = matches!(&host, ShellHost::Remote(name) if split_attach_host(name).is_some());
    let kill_on_close = matches!(&host, ShellHost::Remote(_)) && !attached;
    let initial_ids =
        mux_identity.and_then(|(session, pane)| parse_persisted_mux_identity(session, pane));
    let task_shared = Arc::clone(&shared);
    let task = tokio::spawn(remote_shell_task(
        pane,
        host,
        requirements,
        cwd,
        initial_ids,
        actions,
        paths,
        task_shared,
        flow,
        scrollback,
    ));
    RemoteShell {
        input: Some(input),
        input_queued,
        shared,
        task,
        kill_on_close,
        attached,
    }
}

const REMOTE_CLIENT_POOL_CAPACITY: usize = 32;
const AUTO_PROBE_CONCURRENCY: usize = REMOTE_CLIENT_POOL_CAPACITY;
const AUTO_PROBE_DEADLINE: Duration = Duration::from_secs(3);

// Blackholed probes must release slots early enough for later waves to start.
fn auto_probe_budget(target_count: usize) -> Duration {
    let waves = target_count.max(1).div_ceil(AUTO_PROBE_CONCURRENCY);
    let millis = (AUTO_PROBE_DEADLINE.as_millis() / waves as u128).max(1);
    Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
}
const REMOTE_CLIENT_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const REMOTE_CLIENT_POOL_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RemoteClientPoolKey {
    endpoint: String,
    token_digest: [u8; 32],
}

struct PooledRemoteClient {
    client: Arc<MuxClient>,
    last_used: Instant,
}

fn remote_client_pool() -> &'static Mutex<HashMap<RemoteClientPoolKey, PooledRemoteClient>> {
    static POOL: OnceLock<Mutex<HashMap<RemoteClientPoolKey, PooledRemoteClient>>> =
        OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn remote_client_pool_key(host: &crate::hosts::RemoteHost) -> RemoteClientPoolKey {
    let token = if host.endpoint.starts_with("ssh://") {
        String::new()
    } else {
        hosts::remote_host_token(host)
    };
    RemoteClientPoolKey {
        endpoint: host.endpoint.clone(),
        token_digest: sha2::Sha256::digest(token.as_bytes()).into(),
    }
}

fn prune_remote_client_pool(
    pool: &mut HashMap<RemoteClientPoolKey, PooledRemoteClient>,
    idle_timeout: Duration,
) {
    let now = Instant::now();
    pool.retain(|_, entry| {
        entry.client.is_connected()
            && (Arc::strong_count(&entry.client) > 1
                || now.saturating_duration_since(entry.last_used) < idle_timeout)
    });
}

fn ensure_remote_client_pool_sweeper() {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        let _task = tokio::spawn(async {
            loop {
                tokio::time::sleep(REMOTE_CLIENT_POOL_SWEEP_INTERVAL).await;
                let mut pool = remote_client_pool().lock().unwrap();
                prune_remote_client_pool(&mut pool, REMOTE_CLIENT_POOL_IDLE_TIMEOUT);
            }
        });
    });
}

async fn connect_host_shared_with_idle_timeout(
    host: &crate::hosts::RemoteHost,
    idle_timeout: Duration,
) -> eyre::Result<Arc<MuxClient>> {
    ensure_remote_client_pool_sweeper();
    let key = remote_client_pool_key(host);
    {
        let mut pool = remote_client_pool().lock().unwrap();
        prune_remote_client_pool(&mut pool, idle_timeout);
        if let Some(entry) = pool.get_mut(&key) {
            entry.last_used = Instant::now();
            return Ok(entry.client.clone());
        }
    }

    let ssh = host.endpoint.starts_with("ssh://");
    let timeout = if ssh {
        CONNECT_TIMEOUT
    } else {
        Duration::from_secs(3)
    };
    let client = if ssh {
        tokio::time::timeout(timeout, MuxClient::connect_ssh(&host.endpoint)).await??
    } else {
        tokio::time::timeout(timeout, hosts::connect_remote_host(host, false)).await??
    };
    let client = Arc::new(client);

    let mut pool = remote_client_pool().lock().unwrap();
    prune_remote_client_pool(&mut pool, idle_timeout);
    if let Some(entry) = pool.get_mut(&key) {
        entry.last_used = Instant::now();
        return Ok(entry.client.clone());
    }
    if pool.len() >= REMOTE_CLIENT_POOL_CAPACITY
        && let Some(oldest) = pool
            .iter()
            .filter(|(_, entry)| Arc::strong_count(&entry.client) == 1)
            .min_by_key(|(_, entry)| entry.last_used)
            .or_else(|| pool.iter().min_by_key(|(_, entry)| entry.last_used))
            .map(|(key, _)| key.clone())
    {
        pool.remove(&oldest);
    }
    pool.insert(
        key,
        PooledRemoteClient {
            client: client.clone(),
            last_used: Instant::now(),
        },
    );
    Ok(client)
}

async fn connect_host_shared(host: &crate::hosts::RemoteHost) -> eyre::Result<Arc<MuxClient>> {
    connect_host_shared_with_idle_timeout(host, REMOTE_CLIENT_POOL_IDLE_TIMEOUT).await
}

async fn connect_ssh_shared(endpoint: &str) -> eyre::Result<Arc<MuxClient>> {
    let host = crate::hosts::RemoteHost {
        name: endpoint.to_owned(),
        endpoint: endpoint.to_owned(),
        tags: Vec::new(),
        repos: Vec::new(),
        engine_endpoint: None,
        token: None,
        tailscale: false,
    };
    connect_host_shared(&host).await
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct AutoHostScore {
    active_panes: usize,
    latency_micros: u64,
    speculative: usize,
}

fn best_auto_host<'a>(
    candidates: impl IntoIterator<Item = (&'a str, AutoHostScore)>,
) -> Option<&'a str> {
    candidates
        .into_iter()
        .min_by_key(|(_, score)| *score)
        .map(|(name, _)| name)
}

fn static_requirement_matches(
    target: &crate::hosts::NodePlacementTarget,
    requirement: &str,
) -> bool {
    if let Some(tag) = requirement.strip_prefix("tag:") {
        target
            .host
            .tags
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(tag))
            || target.declared.as_ref().is_some_and(|declared| {
                declared
                    .tags
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(tag))
            })
    } else if let Some(repo) = requirement
        .strip_prefix("repo:")
        .or_else(|| requirement.strip_prefix("repository:"))
    {
        target
            .host
            .repos
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(repo))
            || target.declared.as_ref().is_some_and(|declared| {
                declared
                    .repositories
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(repo))
            })
    } else if let Some(provider) = requirement.strip_prefix("provider:") {
        target.declared.as_ref().is_some_and(|declared| {
            declared
                .providers
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(provider))
        })
    } else if let Some(os) = requirement.strip_prefix("os:") {
        target
            .declared
            .as_ref()
            .and_then(|declared| declared.os.as_deref())
            .is_none_or(|declared| declared.eq_ignore_ascii_case(os))
    } else if let Some(arch) = requirement.strip_prefix("arch:") {
        target
            .declared
            .as_ref()
            .and_then(|declared| declared.arch.as_deref())
            .is_none_or(|declared| declared.eq_ignore_ascii_case(arch))
    } else {
        true
    }
}

fn static_requirements_match(
    target: &crate::hosts::NodePlacementTarget,
    requirements: &[String],
) -> bool {
    requirements
        .iter()
        .all(|requirement| static_requirement_matches(target, requirement))
}

fn static_requirement_mismatches(
    target: &crate::hosts::NodePlacementTarget,
    requirements: &[String],
) -> Vec<String> {
    requirements
        .iter()
        .filter(|requirement| !static_requirement_matches(target, requirement))
        .cloned()
        .collect()
}

fn dynamic_requirements_match(os: &str, arch: &str, requirements: &[String]) -> bool {
    requirements.iter().all(|requirement| {
        if let Some(required_os) = requirement.strip_prefix("os:") {
            os.eq_ignore_ascii_case(required_os)
        } else if let Some(required_arch) = requirement.strip_prefix("arch:") {
            arch.eq_ignore_ascii_case(required_arch)
        } else {
            true
        }
    })
}

enum AutoProbeOutcome {
    Candidate(String, AutoHostScore, Arc<MuxClient>),
    Incompatible {
        name: String,
        os: std::sync::Arc<str>,
        arch: std::sync::Arc<str>,
    },
    AtCapacity {
        name: String,
        active_panes: usize,
        max_concurrency: usize,
    },
    Misconfigured {
        name: String,
        error: String,
    },
    Unreachable {
        name: String,
    },
    TimedOut {
        name: String,
    },
}

struct AutoProbeStatus {
    os: std::sync::Arc<str>,
    arch: std::sync::Arc<str>,
    panes: usize,
    active_panes: Option<usize>,
}

impl From<hl_mux::wire::ServerStatus> for AutoProbeStatus {
    fn from(status: hl_mux::wire::ServerStatus) -> Self {
        Self {
            os: status.os.into(),
            arch: status.arch.into(),
            panes: status.panes,
            active_panes: status.active_panes,
        }
    }
}

impl From<hl_mux::wire::NodeStatus> for AutoProbeStatus {
    fn from(status: hl_mux::wire::NodeStatus) -> Self {
        Self {
            os: status.os,
            arch: status.arch,
            panes: status.panes,
            active_panes: status.active_panes,
        }
    }
}

async fn request_auto_host_status(client: &Arc<MuxClient>) -> Option<AutoProbeStatus> {
    let request = if client.supports_capability(hl_mux::wire::CAPABILITY_NODE_STATUS) {
        Request::NodeStatus
    } else {
        Request::ServerStatus
    };
    let response = tokio::time::timeout(Duration::from_secs(2), client.request(request)).await;
    match response {
        Ok(Ok(Response::NodeStatus(status))) => Some(AutoProbeStatus::from(status)),
        Ok(Ok(Response::ServerStatus(status))) => Some(AutoProbeStatus::from(status)),
        _ => None,
    }
}

fn auto_host_status_compatible(
    target: &crate::hosts::NodePlacementTarget,
    status: &AutoProbeStatus,
    requirements: &[String],
) -> bool {
    dynamic_requirements_match(&status.os, &status.arch, requirements)
        && target
            .declared
            .as_ref()
            .and_then(|declared| declared.max_concurrency)
            .is_none_or(|max| status.active_panes.unwrap_or(status.panes) < max)
}

async fn probe_auto_host(
    target: crate::hosts::NodePlacementTarget,
    requirements: &[String],
) -> AutoProbeOutcome {
    if let Some(error) = target.pre_error.clone() {
        return AutoProbeOutcome::Misconfigured {
            name: target.host.name.clone(),
            error,
        };
    }
    let client =
        tokio::time::timeout(Duration::from_secs(4), connect_host_shared(&target.host)).await;
    let Ok(Ok(client)) = client else {
        return AutoProbeOutcome::Unreachable {
            name: target.host.name.clone(),
        };
    };
    let started = std::time::Instant::now();
    let Some(status) = request_auto_host_status(&client).await else {
        return AutoProbeOutcome::Unreachable {
            name: target.host.name.clone(),
        };
    };
    if !dynamic_requirements_match(&status.os, &status.arch, requirements) {
        return AutoProbeOutcome::Incompatible {
            name: target.host.name.clone(),
            os: status.os,
            arch: status.arch,
        };
    }
    if let Some(max_concurrency) = target
        .declared
        .as_ref()
        .and_then(|declared| declared.max_concurrency)
    {
        let active_panes = status.active_panes.unwrap_or(status.panes);
        if active_panes >= max_concurrency {
            return AutoProbeOutcome::AtCapacity {
                name: target.host.name.clone(),
                active_panes,
                max_concurrency,
            };
        }
    }
    let latency = started.elapsed();
    AutoProbeOutcome::Candidate(
        target.host.name,
        AutoHostScore {
            active_panes: status.active_panes.unwrap_or(status.panes),
            speculative: usize::from(target.speculative),
            latency_micros: latency.as_micros().min(u128::from(u64::MAX)) as u64,
        },
        client,
    )
}

async fn probe_auto_host_with_budget(
    target: crate::hosts::NodePlacementTarget,
    requirements: &[String],
    budget: Duration,
) -> AutoProbeOutcome {
    let name = target.host.name.clone();
    tokio::time::timeout(budget, probe_auto_host(target, requirements))
        .await
        .unwrap_or(AutoProbeOutcome::TimedOut { name })
}

fn summarize_failure_list(values: &[String]) -> String {
    const SHOWN: usize = 4;
    let shown = values.len().min(SHOWN);
    let mut summary = values[..shown].join(", ");
    if values.len() > shown {
        summary = format!("{summary}, +{} more", values.len() - shown);
    }
    summary
}

fn automatic_placement_plan_command(requirements: &[String]) -> String {
    let mut command = "hyperlattice nodes plan".to_owned();
    for requirement in requirements {
        command.push_str(" --require ");
        command.push_str(&shell_words::quote(requirement));
    }
    command
}

fn automatic_placement_failure(
    requirements: &[String],
    incompatible: &[String],
    at_capacity: &[String],
    misconfigured: &[String],
    unreachable: &[String],
) -> String {
    let plan_command = automatic_placement_plan_command(requirements);
    let mut details = Vec::new();
    if !incompatible.is_empty() {
        details.push(format!(
            "os/arch mismatch: {}",
            summarize_failure_list(incompatible)
        ));
    }
    if !at_capacity.is_empty() {
        details.push(format!(
            "at capacity: {}",
            summarize_failure_list(at_capacity)
        ));
    }
    if !misconfigured.is_empty() {
        details.push(format!(
            "misconfigured: {}",
            summarize_failure_list(misconfigured)
        ));
    }
    if !details.is_empty() && !unreachable.is_empty() {
        details.push(format!(
            "unreachable: {}",
            summarize_failure_list(unreachable)
        ));
    }
    if !details.is_empty() {
        let requirements = if requirements.is_empty() {
            "the automatic placement criteria".to_owned()
        } else {
            requirements.join(" ")
        };
        return format!(
            "no reachable host matches {}; {} (run `{plan_command}` for a placement breakdown)",
            requirements,
            details.join("; ")
        );
    }
    if !unreachable.is_empty() {
        return format!(
            "`--node auto` could not reach any static, registered, or discovered host ({}); run `{plan_command}` for a placement breakdown",
            summarize_failure_list(unreachable)
        );
    }
    format!(
        "`--node auto` could not reach any static, registered, or discovered host; run `{plan_command}` for a placement breakdown"
    )
}

struct AutoHostSelection {
    name: String,
    score: AutoHostScore,
    client: Arc<MuxClient>,
    cached: bool,
}

const AUTO_PLACEMENT_CACHE_MAX_AGE_SECONDS: i64 = 300;

fn cached_auto_host_candidate(
    paths: &Paths,
    targets: &[crate::hosts::NodePlacementTarget],
    requirements: &[String],
) -> Option<(usize, AutoHostScore)> {
    let now = chrono::Utc::now();
    let mut target_indices = HashMap::<&str, usize>::new();
    for (index, target) in targets.iter().enumerate() {
        target_indices.insert(target.host.name.as_str(), index);
        for alias in &target.aliases {
            target_indices.insert(alias.as_str(), index);
        }
    }
    let mut seen_targets = targets
        .iter()
        .map(|target| target.pre_error.is_some())
        .collect::<Vec<_>>();
    let mut candidates = Vec::new();
    let mut cache_usable = true;
    hosts::fold_node_cache(paths, (), |_, report: hosts::NodePlacementCacheEntry| {
        if !cache_usable {
            return;
        }
        let mut matched = Vec::new();
        if let Some(index) = target_indices.get(report.name.as_str()) {
            matched.push(*index);
        }
        for alias in &report.aliases {
            if let Some(index) = target_indices.get(alias.as_str()) {
                matched.push(*index);
            }
        }
        if matched.is_empty() {
            return;
        }
        matched.sort_unstable();
        matched.dedup();
        if !report.probed_at.is_some_and(|probed_at| {
            (now - probed_at).num_seconds() <= AUTO_PLACEMENT_CACHE_MAX_AGE_SECONDS
        }) {
            cache_usable = false;
            return;
        }
        for index in matched {
            seen_targets[index] = true;
            let target = &targets[index];
            if target.pre_error.is_some() || !report.online {
                continue;
            }
            let Some(node) = report.node.as_ref() else {
                cache_usable = false;
                return;
            };
            if !dynamic_requirements_match(&node.os, &node.arch, requirements) {
                continue;
            }
            let Some(active_panes) = report.active_panes.or(report.panes) else {
                cache_usable = false;
                return;
            };
            if target
                .declared
                .as_ref()
                .and_then(|declared| declared.max_concurrency)
                .is_some_and(|max| active_panes >= max)
            {
                continue;
            }
            candidates.push((
                index,
                AutoHostScore {
                    active_panes,
                    latency_micros: report
                        .rtt_ms
                        .map_or(u64::MAX, |rtt| (rtt * 1_000.0).min(u64::MAX as f64) as u64),
                    speculative: usize::from(target.speculative),
                },
            ));
        }
    })
    .ok()?;
    if !cache_usable || seen_targets.iter().any(|seen| !seen) {
        return None;
    }
    candidates.into_iter().min_by_key(|(_, score)| *score)
}

struct AutoStaticFilter {
    name: String,
    mismatches: String,
}

struct AutoProbeBatch {
    statically_filtered: Vec<AutoStaticFilter>,
    probed_hosts: Vec<String>,
    capacity_limits: HashMap<String, usize>,
    matched_count: usize,
    probe_budget: Duration,
    outcomes: Vec<AutoProbeOutcome>,
}

struct AutoPlacementInputs {
    matched: Vec<crate::hosts::NodePlacementTarget>,
    statically_filtered: Vec<AutoStaticFilter>,
}

async fn automatic_placement_inputs(
    paths: &Paths,
    requirements: &[String],
    include_static_details: bool,
) -> eyre::Result<AutoPlacementInputs> {
    let targets = hosts::node_placement_targets(paths).await?;
    if targets.is_empty() {
        eyre::bail!(
            "`--node auto` needs a static nodes.toml entry, a registered host, or Tailscale discovery; run `hyperlattice nodes init` or `hyperlattice hosts add <name> ssh://...`"
        );
    }
    let mut matched = Vec::new();
    let mut statically_filtered = Vec::new();
    for target in targets {
        if static_requirements_match(&target, requirements) {
            matched.push(target);
        } else if include_static_details {
            let mismatches = static_requirement_mismatches(&target, requirements);
            statically_filtered.push(AutoStaticFilter {
                name: target.host.name.clone(),
                mismatches: mismatches.join(", "),
            });
        }
    }
    Ok(AutoPlacementInputs {
        matched,
        statically_filtered,
    })
}

async fn probe_matched_auto_hosts(
    inputs: AutoPlacementInputs,
    requirements: &[String],
    include_plan_details: bool,
) -> AutoProbeBatch {
    use futures_util::StreamExt as _;
    let matched_count = inputs.matched.len();
    let (probed_hosts, capacity_limits) = if include_plan_details {
        let probed_hosts = inputs
            .matched
            .iter()
            .map(|target| target.host.name.clone())
            .collect();
        let capacity_limits = inputs
            .matched
            .iter()
            .filter_map(|target| {
                let limit = target
                    .declared
                    .as_ref()
                    .and_then(|declared| declared.max_concurrency)?;
                Some((target.host.name.clone(), limit))
            })
            .collect();
        (probed_hosts, capacity_limits)
    } else {
        (Vec::new(), HashMap::new())
    };
    let probe_budget = auto_probe_budget(matched_count);
    let mut pending = futures_util::stream::iter(
        inputs
            .matched
            .into_iter()
            .map(|target| probe_auto_host_with_budget(target, requirements, probe_budget)),
    )
    .buffer_unordered(AUTO_PROBE_CONCURRENCY);
    let deadline = tokio::time::Instant::now() + AUTO_PROBE_DEADLINE;
    let mut outcomes = Vec::new();
    while let Ok(Some(outcome)) = tokio::time::timeout_at(deadline, pending.next()).await {
        outcomes.push(outcome);
    }
    AutoProbeBatch {
        statically_filtered: inputs.statically_filtered,
        probed_hosts,
        capacity_limits,
        matched_count,
        probe_budget,
        outcomes,
    }
}

async fn probe_auto_hosts(paths: &Paths, requirements: &[String]) -> eyre::Result<AutoProbeBatch> {
    let inputs = automatic_placement_inputs(paths, requirements, true).await?;
    Ok(probe_matched_auto_hosts(inputs, requirements, true).await)
}

async fn validate_cached_auto_host(
    target: crate::hosts::NodePlacementTarget,
    requirements: &[String],
) -> Option<AutoHostSelection> {
    let client =
        tokio::time::timeout(Duration::from_secs(4), connect_host_shared(&target.host)).await;
    let Ok(Ok(client)) = client else {
        return None;
    };
    let started = std::time::Instant::now();
    let status = request_auto_host_status(&client).await?;
    if !auto_host_status_compatible(&target, &status, requirements) {
        return None;
    }
    let latency = started.elapsed();
    Some(AutoHostSelection {
        name: target.host.name.clone(),
        score: AutoHostScore {
            active_panes: status.active_panes.unwrap_or(status.panes),
            speculative: usize::from(target.speculative),
            latency_micros: latency.as_micros().min(u128::from(u64::MAX)) as u64,
        },
        client,
        cached: true,
    })
}

fn cached_auto_validation_grace(score: &AutoHostScore) -> Duration {
    let observed = Duration::from_micros(score.latency_micros.min(1_000_000));
    // Fresh connections usually need several round trips before the status response arrives.
    (observed * 4 + Duration::from_millis(150))
        .clamp(Duration::from_millis(250), Duration::from_secs(1))
}

async fn select_auto_host(
    paths: &Paths,
    requirements: &[String],
) -> eyre::Result<AutoHostSelection> {
    let inputs = automatic_placement_inputs(paths, requirements, false).await?;
    let cached = cached_auto_host_candidate(paths, &inputs.matched, requirements)
        .map(|(target_index, score)| (inputs.matched[target_index].clone(), score));
    let batch = if let Some((target, score)) = cached {
        let validation = validate_cached_auto_host(target, requirements);
        tokio::pin!(validation);
        let grace = tokio::time::sleep(cached_auto_validation_grace(&score));
        tokio::pin!(grace);
        let mut validation_finished = false;
        tokio::select! {
            selection = &mut validation => {
                if let Some(selection) = selection {
                    return Ok(selection);
                }
                validation_finished = true;
            }
            _ = &mut grace => {}
        }

        let live = probe_matched_auto_hosts(inputs, requirements, false);
        tokio::pin!(live);
        if validation_finished {
            live.await
        } else {
            tokio::select! {
                selection = &mut validation => {
                    if let Some(selection) = selection {
                        return Ok(selection);
                    }
                    live.await
                }
                batch = &mut live => batch,
            }
        }
    } else {
        probe_matched_auto_hosts(inputs, requirements, false).await
    };
    finish_auto_host_selection(batch, requirements)
}

fn finish_auto_host_selection(
    batch: AutoProbeBatch,
    requirements: &[String],
) -> eyre::Result<AutoHostSelection> {
    if batch.matched_count == 0 {
        eyre::bail!(
            "no static, registered, or discovered host matches {}; declare capabilities in nodes.toml or use `hyperlattice hosts add --tag <tag> --repo <repo> ...`",
            requirements.join(" ")
        );
    }
    let mut probes = Vec::new();
    let mut rejections = Vec::new();
    for outcome in batch.outcomes {
        match outcome {
            AutoProbeOutcome::Candidate(name, score, client) => {
                probes.push((name, score, client));
            }
            outcome => rejections.push(outcome),
        }
    }
    if probes.is_empty() {
        let mut incompatible = Vec::new();
        let mut at_capacity = Vec::new();
        let mut misconfigured = Vec::new();
        let mut unreachable = Vec::new();
        for outcome in rejections {
            match outcome {
                AutoProbeOutcome::Incompatible { name, os, arch } => {
                    incompatible.push(format!("{name}({os}/{arch})"));
                }
                AutoProbeOutcome::AtCapacity {
                    name,
                    active_panes,
                    max_concurrency,
                } => {
                    at_capacity.push(format!("{name}({active_panes}/{max_concurrency})"));
                }
                AutoProbeOutcome::Misconfigured { name, error } => {
                    misconfigured.push(format!("{name}({error})"));
                }
                AutoProbeOutcome::Unreachable { name } => unreachable.push(name),
                AutoProbeOutcome::TimedOut { name } => {
                    unreachable.push(format!("{name}(probe timeout)"));
                }
                AutoProbeOutcome::Candidate(_, _, _) => {
                    unreachable!("candidates are not placement rejections")
                }
            }
        }
        eyre::bail!(automatic_placement_failure(
            requirements,
            &incompatible,
            &at_capacity,
            &misconfigured,
            &unreachable,
        ));
    }
    let (name, score, client) = probes
        .into_iter()
        .min_by_key(|(_, score, _)| *score)
        .expect("non-empty probes include a best host");
    Ok(AutoHostSelection {
        name,
        score,
        client,
        cached: false,
    })
}

#[derive(Clone, Debug, serde::Serialize)]
struct AutoPlacementPlanRow {
    name: String,
    result: String,
    active_panes: Option<usize>,
    max_concurrency: Option<usize>,
    latency_ms: Option<u64>,
    detail: String,
    selected: bool,
}

#[derive(serde::Serialize)]
struct AutoPlacementPlan {
    requirements: Vec<String>,
    selected: Option<String>,
    rows: Vec<AutoPlacementPlanRow>,
}

async fn automatic_placement_plan(
    paths: &Paths,
    requirements: &[String],
) -> eyre::Result<AutoPlacementPlan> {
    let batch = probe_auto_hosts(paths, requirements).await?;
    let selected = best_auto_host(batch.outcomes.iter().filter_map(|outcome| match outcome {
        AutoProbeOutcome::Candidate(name, score, _) => Some((name.as_str(), *score)),
        _ => None,
    }))
    .map(str::to_owned);
    let AutoProbeBatch {
        statically_filtered,
        probed_hosts,
        capacity_limits,
        matched_count: _,
        probe_budget,
        outcomes,
    } = batch;
    let mut rows = Vec::new();
    for filtered in statically_filtered {
        rows.push(AutoPlacementPlanRow {
            name: filtered.name,
            result: "filtered".into(),
            active_panes: None,
            max_concurrency: None,
            latency_ms: None,
            detail: format!("does not match {}", filtered.mismatches),
            selected: false,
        });
    }
    let mut completed = HashSet::new();
    for outcome in outcomes {
        match outcome {
            AutoProbeOutcome::Candidate(name, score, _) => {
                completed.insert(name.clone());
                let is_selected = selected.as_ref() == Some(&name);
                let max_concurrency = capacity_limits.get(&name).copied();
                rows.push(AutoPlacementPlanRow {
                    name,
                    result: if is_selected {
                        "selected".into()
                    } else {
                        "candidate".into()
                    },
                    active_panes: Some(score.active_panes),
                    max_concurrency,
                    latency_ms: Some(score.latency_micros / 1000),
                    detail: if score.speculative == 0 {
                        "eligible".into()
                    } else {
                        "eligible speculative candidate".into()
                    },
                    selected: is_selected,
                });
            }
            AutoProbeOutcome::Incompatible { name, os, arch } => {
                completed.insert(name.clone());
                rows.push(AutoPlacementPlanRow {
                    name,
                    result: "incompatible".into(),
                    active_panes: None,
                    max_concurrency: None,
                    latency_ms: None,
                    detail: format!("advertises {os}/{arch}"),
                    selected: false,
                });
            }
            AutoProbeOutcome::AtCapacity {
                name,
                active_panes,
                max_concurrency,
            } => {
                completed.insert(name.clone());
                rows.push(AutoPlacementPlanRow {
                    name,
                    result: "at-capacity".into(),
                    active_panes: Some(active_panes),
                    max_concurrency: Some(max_concurrency),
                    latency_ms: None,
                    detail: "reached the declared concurrency limit".into(),
                    selected: false,
                });
            }
            AutoProbeOutcome::Misconfigured { name, error } => {
                completed.insert(name.clone());
                rows.push(AutoPlacementPlanRow {
                    name,
                    result: "misconfigured".into(),
                    active_panes: None,
                    max_concurrency: None,
                    latency_ms: None,
                    detail: error,
                    selected: false,
                });
            }
            AutoProbeOutcome::Unreachable { name } => {
                completed.insert(name.clone());
                rows.push(AutoPlacementPlanRow {
                    name,
                    result: "unreachable".into(),
                    active_panes: None,
                    max_concurrency: None,
                    latency_ms: None,
                    detail: "connect/status probe failed".into(),
                    selected: false,
                });
            }
            AutoProbeOutcome::TimedOut { name } => {
                completed.insert(name.clone());
                rows.push(AutoPlacementPlanRow {
                    name,
                    result: "timeout".into(),
                    active_panes: None,
                    max_concurrency: None,
                    latency_ms: None,
                    detail: format!(
                        "probe exceeded the {}ms wave budget",
                        probe_budget.as_millis()
                    ),
                    selected: false,
                });
            }
        }
    }
    for name in probed_hosts {
        if !completed.contains(&name) {
            rows.push(AutoPlacementPlanRow {
                name,
                result: "timeout".into(),
                active_panes: None,
                max_concurrency: None,
                latency_ms: None,
                detail: "probe did not start or complete within 3s".into(),
                selected: false,
            });
        }
    }
    fn plan_rank(row: &AutoPlacementPlanRow) -> usize {
        match row.result.as_str() {
            "selected" => 0,
            "candidate" => 1,
            "at-capacity" => 2,
            "incompatible" => 3,
            "misconfigured" => 4,
            "unreachable" => 5,
            "timeout" => 6,
            _ => 7,
        }
    }
    rows.sort_by(|left, right| {
        plan_rank(left)
            .cmp(&plan_rank(right))
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(AutoPlacementPlan {
        requirements: requirements.to_vec(),
        selected,
        rows,
    })
}

fn auto_placement_plan_table(rows: &[AutoPlacementPlanRow]) -> Vec<String> {
    const HEADERS: [&str; 5] = ["NAME", "RESULT", "ACTIVE", "RTT", "DETAIL"];
    let values = rows
        .iter()
        .map(|row| {
            vec![
                row.name.clone(),
                row.result.clone(),
                match (row.active_panes, row.max_concurrency) {
                    (Some(active), Some(max)) => format!("{active}/{max}"),
                    (Some(active), None) => active.to_string(),
                    _ => "-".into(),
                },
                row.latency_ms
                    .map_or_else(|| "-".into(), |latency| format!("{latency}ms")),
                row.detail.clone(),
            ]
        })
        .collect::<Vec<_>>();
    let widths = HEADERS.iter().enumerate().map(|(column, header)| {
        values.iter().fold(
            unicode_width::UnicodeWidthStr::width(*header),
            |width, row| width.max(unicode_width::UnicodeWidthStr::width(row[column].as_str())),
        )
    });
    let render_row = |values: &[String], widths: &[usize]| {
        let mut line = String::new();
        for (column, value) in values.iter().enumerate() {
            if column > 0 {
                line.push_str("  ");
            }
            line.push_str(value);
            if column + 1 < values.len() {
                let value_width = unicode_width::UnicodeWidthStr::width(value.as_str());
                line.push_str(&" ".repeat(widths[column].saturating_sub(value_width)));
            }
        }
        line
    };
    let widths = widths.collect::<Vec<_>>();
    let headers = HEADERS
        .iter()
        .map(|header| (*header).to_owned())
        .collect::<Vec<_>>();
    let mut lines = vec![render_row(&headers, &widths)];
    lines.extend(values.iter().map(|row| render_row(row, &widths)));
    lines
}

pub(crate) async fn print_automatic_placement_plan(
    paths: &Paths,
    requirements: &[String],
    json: bool,
) -> eyre::Result<()> {
    let plan = automatic_placement_plan(paths, requirements).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    if requirements.is_empty() {
        println!("automatic placement plan");
    } else {
        println!("automatic placement plan for {}", requirements.join(" "));
    }
    for line in auto_placement_plan_table(&plan.rows) {
        println!("{line}");
    }
    let eligible = plan
        .rows
        .iter()
        .filter(|row| matches!(row.result.as_str(), "selected" | "candidate"))
        .count();
    match plan.selected {
        Some(selected) => println!(
            "selected {selected} ({eligible}/{} nodes eligible)",
            plan.rows.len()
        ),
        None => println!("no eligible automatic-placement host"),
    }
    Ok(())
}

enum WatchOutcome {
    Ended,
    Disconnected,
}

async fn inspect_session_for_attach(
    client: &Arc<MuxClient>,
    target: &str,
) -> eyre::Result<hl_mux::model::SessionInspection> {
    let result = client
        .request(Request::InspectSession {
            target: target.to_owned(),
            since_revision: None,
        })
        .await;
    match result {
        Ok(Response::Session(inspection)) => Ok(inspection),
        Ok(_) => eyre::bail!("unexpected remote session inspection response"),
        Err(error) if target.is_empty() && error.to_string().contains("specify a session") => {
            if let Ok(Response::Sessions(sessions)) = client.request(Request::ListSessions).await {
                let choices = sessions
                    .iter()
                    .map(|session| {
                        format!(
                            "{} ({})",
                            session.id.short(),
                            session.label.as_deref().unwrap_or("unlabeled")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                eyre::bail!(
                    "remote host has {} sessions; specify a session{}",
                    sessions.len(),
                    if choices.is_empty() {
                        String::new()
                    } else {
                        format!(": {choices}")
                    }
                );
            }
            Err(error)
        }
        Err(error) => Err(error),
    }
}

fn select_attach_pane(
    inspection: &SessionInspection,
    session_target: &str,
) -> eyre::Result<PaneId> {
    let mut parts = session_target.split('/');
    let _session = parts.next().unwrap_or("");
    let pane_target = parts.next();
    if parts.next().is_some() {
        eyre::bail!("invalid remote pane target; use <session>/<pane>");
    }
    if let Some(target) = pane_target.filter(|target| !target.is_empty()) {
        let matches = inspection
            .windows
            .iter()
            .flat_map(|window| &window.panes)
            .filter(|pane| {
                pane.as_str() == target || pane.short() == target || pane.suffix() == target
            })
            .collect::<Vec<_>>();
        return match matches.as_slice() {
            [pane] => Ok((*pane).clone()),
            [] => eyre::bail!("pane not found: {target}"),
            _ => eyre::bail!("pane target is ambiguous: {target}"),
        };
    }
    if pane_target.is_some() {
        eyre::bail!("invalid remote pane target; use <session>/<pane>");
    }
    let window = inspection
        .windows
        .iter()
        .find(|window| window.active)
        .or_else(|| inspection.windows.first())
        .ok_or_else(|| eyre::eyre!("remote session has no windows"))?;
    window
        .focused_pane
        .clone()
        .or_else(|| window.panes.first().cloned())
        .ok_or_else(|| eyre::eyre!("remote session has no panes"))
}

async fn scan_reattach(
    client: &Arc<MuxClient>,
    cwd: Option<&PathBuf>,
) -> Option<(SessionId, hl_mux::model::PaneId)> {
    let wanted = local_pane_label(cwd.map(|path| path.as_path()));
    let Response::Sessions(sessions) = client.request(Request::ListSessions).await.ok()? else {
        return None;
    };
    let mut stale_sessions = Vec::new();
    let mut found = None;
    for session in sessions
        .iter()
        .filter(|session| session.label.as_deref() == Some(LOCAL_SESSION_LABEL))
    {
        let Response::Panes(panes) = client
            .request(Request::ListPanes {
                session: Some(session.id.to_string()),
                since_revision: None,
            })
            .await
            .ok()?
        else {
            continue;
        };
        let mut live = false;
        for pane in panes {
            if matches!(pane.status, PaneStatus::Running) {
                live = true;
                let claimed = claimed_local_panes().lock().unwrap().contains(&pane.id);
                let watched = pane.output_subscribers > 0;
                if found.is_none()
                    && !claimed
                    && !watched
                    && pane.label.as_deref() == Some(wanted.as_str())
                {
                    claimed_local_panes()
                        .lock()
                        .unwrap()
                        .insert(pane.id.clone());
                    found = Some((session.id.clone(), pane.id.clone()));
                }
            }
        }
        if !live {
            stale_sessions.push(session.id.to_string());
        }
    }
    for stale in stale_sessions {
        let _ = client
            .request(Request::KillSessions {
                targets: vec![stale],
            })
            .await;
    }
    found
}

struct RestoreTarget<'a> {
    ids: Option<&'a (SessionId, hl_mux::model::PaneId)>,
    resume_output_offset: Option<u64>,
    require_unwatched: bool,
}

async fn connect_remote(
    host: &ShellHost,
    cwd: Option<&PathBuf>,
    restore: RestoreTarget<'_>,
    shared: &Arc<RemoteShared>,
    paths: &Paths,
    scrollback: usize,
) -> eyre::Result<(
    Arc<MuxClient>,
    OutputSubscription,
    RemoteConnection,
    Option<Vec<u8>>,
    Option<u64>,
    bool,
    bool,
    Option<u64>,
    Option<i32>,
)> {
    let RestoreTarget {
        ids,
        resume_output_offset,
        require_unwatched,
    } = restore;
    let host_name = match host {
        ShellHost::Local => "",
        ShellHost::Remote(name) => endpoint_host(name),
    };
    let attach_session = match host {
        ShellHost::Local => None,
        ShellHost::Remote(name) => split_attach_host(name).map(|(_, session)| session),
    };
    let client = match host {
        ShellHost::Local => {
            let root = paths.data.join("mux");
            Arc::new(
                tokio::time::timeout(CONNECT_TIMEOUT, MuxClient::connect_root(&root, true))
                    .await??,
            )
        }
        ShellHost::Remote(_) if attach_session.is_some() && host_name == "local" => Arc::new(
            tokio::time::timeout(
                CONNECT_TIMEOUT,
                MuxClient::connect_root(&paths.data.join("mux"), true),
            )
            .await??,
        ),
        ShellHost::Remote(_) => match hosts::resolve(paths, host_name) {
            Ok(remote) => connect_host_shared(&remote).await?,
            Err(host_error) => {
                let Some((unified, fallback)) = crate::daemon::peer_mux_endpoints(paths, host_name)
                else {
                    return Err(host_error);
                };
                let probed = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    MuxClient::connect_ssh_existing(&unified),
                )
                .await;
                match probed {
                    Ok(Ok(client)) => Arc::new(client),
                    _ if fallback.is_some() => {
                        connect_ssh_shared(fallback.as_deref().unwrap_or_default()).await?
                    }
                    Ok(Err(error)) => return Err(error),
                    Err(error) => return Err(error.into()),
                }
            }
        },
    };
    let outputs = client.outputs();
    let (rows, cols) = shared.size();
    let scan_guard = if ids.is_none() && matches!(host, ShellHost::Local) {
        Some(reattach_scan_lock().lock().await)
    } else {
        None
    };
    let reattached = if ids.is_none() && matches!(host, ShellHost::Local) {
        scan_reattach(&client, cwd).await
    } else {
        None
    };
    let attached = match attach_session {
        Some(target) if ids.is_none() => {
            let inspection =
                inspect_session_for_attach(&client, target.split('/').next().unwrap_or("")).await?;
            let pane = select_attach_pane(&inspection, target)?;
            Some((inspection.session.id.clone(), pane))
        }
        _ => None,
    };
    let scan_claim = reattached.is_some();
    let ids = reattached.as_ref().or(attached.as_ref()).or(ids);
    if let Some((session, pane)) = ids {
        let require_unwatched = require_unwatched || scan_claim;
        let atomic_unwatched = require_unwatched
            && attach_session.is_none()
            && client.supports_capability(hl_mux::wire::CAPABILITY_STREAM_EXCLUSIVE);
        if require_unwatched && attach_session.is_none() && !atomic_unwatched {
            let Response::Pane(info) = client
                .request(Request::InspectPane {
                    target: pane.to_string(),
                    session: Some(session.to_string()),
                    since_revision: None,
                })
                .await?
            else {
                eyre::bail!("unexpected exact pane inspection response");
            };
            if info.output_subscribers > 0 {
                return Err(ExactPaneWatched.into());
            }
        }
        outputs.set_pane(pane.as_str());
        let wants_resize = shared.applied_size() != Some((rows, cols));
        let Response::Capture(baseline) = client
            .request(Request::StreamPane {
                pane: pane.to_string(),
                session: Some(session.to_string()),
                rows: wants_resize.then_some(rows),
                cols: wants_resize.then_some(cols),
                compressed: true,
                since_output_offset: resume_output_offset,
                after: None,
                require_unwatched: atomic_unwatched,
            })
            .await?
        else {
            eyre::bail!("unexpected remote stream response");
        };
        if wants_resize {
            shared.mark_size_applied_if_current(rows, cols);
        }
        let bytes = baseline
            .decode_bytes()
            .ok_or_else(|| eyre::eyre!("invalid remote baseline encoding"))?;
        let status = match baseline.status {
            PaneStatus::Exited(code) => Some(code),
            PaneStatus::Running | PaneStatus::Closed => None,
        };
        let connection = RemoteConnection {
            client: Arc::clone(&client),
            session: session.clone(),
            pane: pane.clone(),
        };
        return Ok((
            client,
            outputs,
            connection,
            Some(bytes),
            baseline.output_offset,
            baseline.output_delta,
            baseline.scrollback_complete,
            baseline.scrollback_generation,
            status,
        ));
    }

    let host_label = match host {
        ShellHost::Local => "local".to_owned(),
        ShellHost::Remote(host) => host.clone(),
    };
    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some(format!("hyperlattice-shell-{host_label}")),
            window_label: Some(host_label.clone()),
            spawn: SpawnRequest {
                argv: Vec::new(),
                cwd: cwd.map(|path| path.display().to_string()),
                keep_open: true,
                shell: None,
                shell_none: false,
                interactive: false,
                env: Vec::new(),
                label: Some(match host {
                    ShellHost::Local => local_pane_label(cwd.map(|path| path.as_path())),
                    ShellHost::Remote(_) => host_label.clone(),
                }),
                scrollback: Some(scrollback),
                rows: Some(rows),
                cols: Some(cols),
                stream_output: true,
                resume: true,
            },
        })
        .await?
    else {
        eyre::bail!("unexpected remote spawn response");
    };
    let pane = created
        .pane_ids
        .first()
        .cloned()
        .ok_or_else(|| eyre::eyre!("remote mux did not create a pane"))?;
    if matches!(host, ShellHost::Local) {
        claimed_local_panes().lock().unwrap().insert(pane.clone());
    }
    drop(scan_guard);
    outputs.set_pane(pane.as_str());
    let connection = RemoteConnection {
        client: Arc::clone(&client),
        session: created.session_id,
        pane,
    };
    shared.mark_size_applied_if_current(rows, cols);
    Ok((
        client,
        outputs,
        connection,
        None,
        Some(0),
        false,
        false,
        None,
        None,
    ))
}

struct ResyncedRemote {
    output_offset: u64,
    end_of_stream: bool,
}

async fn watch_remote(
    pane: shell::PaneId,
    connection: &RemoteConnection,
    mut outputs: OutputSubscription,
    actions: ActionSender,
    flow: Arc<ShellFlow>,
    initial_output_offset: Option<u64>,
    latest_output_offset: &mut Option<u64>,
) -> WatchOutcome {
    let mut events = connection.client.events();
    let pane_id = connection.pane.to_string();
    let mut expected_output_offset = initial_output_offset;
    *latest_output_offset = initial_output_offset;
    let mut ping_round_trip = Duration::from_secs(2);
    let mut last_latency_ms = None;
    let ping_delay = tokio::time::sleep(Duration::from_secs(1));
    tokio::pin!(ping_delay);
    loop {
        tokio::select! {
            output = outputs.recv() => {
                ping_delay.as_mut().reset(
                    tokio::time::Instant::now() + ACTIVE_OUTPUT_PING_INTERVAL,
                );
                match output {
                    Some(chunk) => {
                        if chunk.pane != pane_id {
                            continue;
                        }
                        let end_of_stream = chunk.is_empty();
                        if let Some(offset) = chunk.offset {
                            if Some(offset) > expected_output_offset {
                                if std::env::var_os("HL_DEBUG_REMOTE").is_some() {
                                    eprintln!("resync before offset={offset} expected={expected_output_offset:?}");
                                }
                                let Some(resynced) = resync_remote(
                                    pane,
                                    connection,
                                    &mut outputs,
                                    &pane_id,
                                    &actions,
                                    &flow,
                                    expected_output_offset,
                                )
                                .await
                                else {
                                    return WatchOutcome::Disconnected;
                                };
                                expected_output_offset = Some(resynced.output_offset);
                                *latest_output_offset = expected_output_offset;
                                if resynced.end_of_stream {
                                    return finish_remote_end(pane, &connection.client, connection, &actions)
                                        .await;
                                }
                            }
                            if !end_of_stream
                                && let Some(expected) = expected_output_offset
                                && offset.saturating_add(chunk.len() as u64) <= expected
                            {
                                continue;
                            }
                        }
                        let Some(mut bytes) = chunk.bytes() else {
                            if chunk.offset.is_some() {
                                let Some(resynced) = resync_remote(
                                    pane,
                                    connection,
                                    &mut outputs,
                                    &pane_id,
                                    &actions,
                                    &flow,
                                    expected_output_offset,
                                )
                                .await
                                else {
                                    return WatchOutcome::Disconnected;
                                };
                                expected_output_offset = Some(resynced.output_offset);
                                *latest_output_offset = expected_output_offset;
                                if resynced.end_of_stream {
                                    return finish_remote_end(pane, &connection.client, connection, &actions)
                                        .await;
                                }
                            }
                            continue;
                        };
                        if let Some(offset) = chunk.offset
                            && !end_of_stream
                            && let Some(expected) = expected_output_offset
                        {
                            if offset > expected {
                                continue;
                            }
                            if offset < expected {
                                let overlap = usize::try_from(expected - offset).unwrap_or(usize::MAX);
                                if overlap >= bytes.len() {
                                    continue;
                                }
                                bytes = bytes.slice(overlap..);
                            }
                            expected_output_offset = Some(expected.max(offset) + bytes.len() as u64);
                            *latest_output_offset = expected_output_offset;
                        }
                        if end_of_stream {
                            if std::env::var_os("HL_DEBUG_REMOTE").is_some() {
                                eprintln!("eof offset={:?} expected={:?}", chunk.offset, expected_output_offset);
                            }
                            return finish_remote_end(pane, &connection.client, connection, &actions).await;
                        }
                        let len = bytes.len();
                        if !flow.take_async(len).await {
                            return WatchOutcome::Disconnected;
                        }
                        if actions
                            .send(Action::Terminal(shell::Msg::Output { pane, bytes, len }))
                            .is_err()
                        {
                            return WatchOutcome::Disconnected;
                        }
                    }
                    None => {
                        return WatchOutcome::Disconnected;
                    }
                }
            }
            event = events.recv() => {
                match event {
                    Ok(event) if event.kind == "mux_disconnected" => return WatchOutcome::Disconnected,
                    Ok(event) if event.kind == "pane_title_changed"
                        && event.pane.as_ref() == Some(&connection.pane) =>
                    {
                        if let Some(title) = event.data.get("title").and_then(|title| title.as_str())
                            && !title.trim().is_empty()
                        {
                            let label = title
                                .chars()
                                .filter(|character| !character.is_control())
                                .collect::<String>();
                            if !label.is_empty() {
                                let _ = actions.send(Action::Terminal(shell::Msg::Label {
                                    pane,
                                    label,
                                }));
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return WatchOutcome::Disconnected,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    _ => {}
                }
            }
            _ = &mut ping_delay => {
                let ping = tokio::time::timeout(
                    adaptive_ping_timeout(ping_round_trip),
                    connection.client.ping_coalesced(Duration::from_secs(4)),
                )
                .await;
                let Ok(Ok(latency)) = ping else {
                    return WatchOutcome::Disconnected;
                };
                ping_round_trip = (ping_round_trip * 3 + latency) / 4;
                let latency_ms = u32::try_from(latency.as_millis()).unwrap_or(u32::MAX);
                if latency_update_needed(last_latency_ms, latency_ms) {
                    last_latency_ms = Some(latency_ms);
                    let _ = actions.send(Action::Terminal(
                        crate::terminal::Msg::Latency { pane, latency_ms },
                    ));
                }
                ping_delay.as_mut().reset(
                    tokio::time::Instant::now() + adaptive_ping_interval(ping_round_trip),
                );
            }
        }
    }
}

async fn send_chunked_output(
    pane: shell::PaneId,
    bytes: Vec<u8>,
    actions: &ActionSender,
    flow: &Arc<ShellFlow>,
) -> bool {
    let bytes = bytes::Bytes::from(bytes);
    for start in (0..bytes.len()).step_by(IO_CHUNK_BYTES) {
        let chunk = bytes.slice(start..(start + IO_CHUNK_BYTES).min(bytes.len()));
        let len = chunk.len();
        if !flow.take_async(len).await {
            return false;
        }
        let _ = actions.send(Action::Terminal(shell::Msg::Output {
            pane,
            bytes: chunk,
            len,
        }));
    }
    true
}

async fn apply_remote_baseline(
    pane: shell::PaneId,
    bytes: Vec<u8>,
    output_delta: bool,
    scrollback_complete: bool,
    scrollback_generation: Option<u64>,
    actions: &ActionSender,
    flow: &Arc<ShellFlow>,
) -> bool {
    if output_delta {
        return send_chunked_output(pane, bytes, actions, flow).await;
    }
    if bytes.len() <= IO_CHUNK_BYTES {
        let _ = actions.send(Action::Terminal(shell::Msg::Resync {
            pane,
            bytes,
            scrollback_complete,
        }));
    } else {
        let _ = actions.send(Action::Terminal(shell::Msg::ResyncStart {
            pane,
            scrollback_complete,
        }));
        if !send_chunked_output(pane, bytes, actions, flow).await {
            return false;
        }
    }
    if let Some(generation) = scrollback_generation {
        let _ = actions.send(Action::Terminal(shell::Msg::ScrollbackGeneration {
            pane,
            generation,
        }));
    }
    true
}

async fn resync_remote(
    pane: shell::PaneId,
    connection: &RemoteConnection,
    outputs: &mut OutputSubscription,
    pane_id: &str,
    actions: &ActionSender,
    flow: &Arc<ShellFlow>,
    since_output_offset: Option<u64>,
) -> Option<ResyncedRemote> {
    let _ = actions.send(Action::Terminal(shell::Msg::Connection {
        pane,
        connection: shell::PaneConnection::Syncing,
    }));
    let request = connection.client.request(Request::StreamPane {
        pane: connection.pane.to_string(),
        session: Some(connection.session.to_string()),
        rows: None,
        cols: None,
        compressed: true,
        since_output_offset,
        after: None,
        require_unwatched: false,
    });
    tokio::pin!(request);
    let timeout = tokio::time::sleep(RESYNC_TIMEOUT);
    tokio::pin!(timeout);
    let mut pending = VecDeque::new();
    let mut pending_wire_bytes = 0usize;
    let response = loop {
        tokio::select! {
            response = &mut request => {
                let Ok(response) = response else {
                    return None;
                };
                break response;
            }
            output = outputs.recv() => {
                let chunk = output?;
                if chunk.pane != pane_id {
                    continue;
                }
                pending_wire_bytes += chunk.wire_bytes.max(1);
                pending.push_back(chunk);
                while pending_wire_bytes > RESYNC_PENDING_WIRE_BYTES && pending.len() > 1 {
                    let Some(old) = pending.pop_front() else {
                        break;
                    };
                    pending_wire_bytes = pending_wire_bytes.saturating_sub(old.wire_bytes.max(1));
                }
            }
            _ = &mut timeout => return None,
        }
    };
    let Response::Capture(baseline) = response else {
        return None;
    };
    let bytes = baseline.decode_bytes()?;
    let mut output_offset = baseline.output_offset?;
    if !apply_remote_baseline(
        pane,
        bytes,
        baseline.output_delta,
        baseline.scrollback_complete,
        baseline.scrollback_generation,
        actions,
        flow,
    )
    .await
    {
        return None;
    }

    let mut end_of_stream = false;
    while let Some(chunk) = pending.pop_front() {
        let mut bytes = chunk.bytes()?;
        let empty = bytes.is_empty();
        if let Some(offset) = chunk.offset {
            if offset > output_offset {
                return None;
            }
            if offset < output_offset {
                let overlap = usize::try_from(output_offset - offset).unwrap_or(usize::MAX);
                if overlap >= bytes.len() {
                    continue;
                }
                bytes = bytes.slice(overlap..);
            }
            output_offset += bytes.len() as u64;
        }
        if empty {
            end_of_stream = true;
            continue;
        }
        let len = bytes.len();
        if !flow.take_async(len).await {
            return None;
        }
        let _ = actions.send(Action::Terminal(shell::Msg::Output { pane, bytes, len }));
    }
    let _ = actions.send(Action::Terminal(shell::Msg::Connection {
        pane,
        connection: shell::PaneConnection::Live,
    }));
    Some(ResyncedRemote {
        output_offset,
        end_of_stream,
    })
}

async fn finish_remote_end(
    pane: shell::PaneId,
    client: &Arc<MuxClient>,
    connection: &RemoteConnection,
    actions: &ActionSender,
) -> WatchOutcome {
    let status = inspect_exit_status(client, connection).await;
    let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, status)));
    let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
    WatchOutcome::Ended
}

async fn inspect_exit_status(
    client: &Arc<MuxClient>,
    connection: &RemoteConnection,
) -> Option<u32> {
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        client.request(Request::InspectPane {
            target: connection.pane.to_string(),
            session: Some(connection.session.to_string()),
            since_revision: None,
        }),
    )
    .await
    .ok()?
    .ok()?;
    let Response::Pane(info) = response else {
        return None;
    };
    match info.status {
        PaneStatus::Exited(code) => u32::try_from(code).ok(),
        PaneStatus::Running | PaneStatus::Closed => None,
    }
}

fn fatal_remote_setup_error(error: &eyre::Error) -> bool {
    let text = error.to_string();
    text.starts_with("remote host not found:")
        || text == "not an ssh endpoint"
        || text.contains("invalid ssh mux endpoint")
}

#[allow(clippy::too_many_arguments)]
async fn remote_shell_task(
    pane: shell::PaneId,
    host: ShellHost,
    requirements: Vec<String>,
    cwd: Option<PathBuf>,
    initial_ids: Option<(SessionId, hl_mux::model::PaneId)>,
    actions: ActionSender,
    paths: Paths,
    shared: Arc<RemoteShared>,
    flow: Arc<ShellFlow>,
    scrollback: usize,
) {
    let mut warmed_auto_client = None;
    let host = if matches!(&host, ShellHost::Remote(name) if name == "auto") {
        match select_auto_host(&paths, &requirements).await {
            Ok(selected) => {
                let _ = actions.send(Action::Terminal(shell::Msg::Host {
                    pane,
                    host: selected.name.clone(),
                }));
                let _ = actions.send(Action::Notify(hl_core::Notice {
                    level: hl_core::NoticeLevel::Info,
                    text: format!(
                        "Auto-selected remote host '{}' ({} active panes, {}ms{}).",
                        selected.name,
                        selected.score.active_panes,
                        selected.score.latency_micros / 1000,
                        if selected.cached {
                            ", cached probe"
                        } else {
                            ""
                        }
                    ),
                }));
                warmed_auto_client = Some(selected.client);
                ShellHost::Remote(selected.name)
            }
            Err(error) => {
                let _ = actions.send(Action::Notify(hl_core::Notice {
                    level: hl_core::NoticeLevel::Warning,
                    text: format!("Could not auto-select a remote host: {error}"),
                }));
                let text = format!(
                    "Could not auto-select a remote host: {error}\r\nConfigure one with `hyperlattice nodes init` or `hyperlattice hosts add <name> ssh://...`, or choose a host explicitly with `/spawn --node <name>`.\r\n"
                );
                let _ = actions.send(Action::Terminal(shell::Msg::Resync {
                    pane,
                    bytes: text.into_bytes(),
                    scrollback_complete: false,
                }));
                let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, Some(1))));
                let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
                return;
            }
        }
    } else {
        host
    };
    let mut ids = initial_ids;
    let mut exact_restore_unverified = ids.is_some();
    let mut resume_output_offset = None;
    let attach_mode = matches!(&host, ShellHost::Remote(name) if split_attach_host(name).is_some());
    let mut reconnect_delay = Duration::from_millis(100);
    let mut initial_connect_delay = Duration::from_millis(500);
    let mut reported_error = false;
    let mut attach_hinted = false;
    loop {
        if shared.closed() && !shared.kill_requested() {
            break;
        }
        let state = if ids.is_some() {
            shell::PaneConnection::Reconnecting
        } else {
            shell::PaneConnection::Connecting
        };
        let _ = actions.send(Action::Terminal(shell::Msg::Connection {
            pane,
            connection: state,
        }));
        let keep_auto_probe_warm = warmed_auto_client.take();
        let established = connect_remote(
            &host,
            cwd.as_ref(),
            RestoreTarget {
                ids: ids.as_ref(),
                resume_output_offset,
                require_unwatched: exact_restore_unverified,
            },
            &shared,
            &paths,
            scrollback,
        )
        .await;
        drop(keep_auto_probe_warm);
        let (
            client,
            outputs,
            connection,
            baseline,
            output_offset,
            baseline_delta,
            baseline_scrollback_complete,
            baseline_scrollback_generation,
            initial_status,
        ) = match established {
            Ok(established) => established,
            Err(error) => {
                if shared.closed() {
                    break;
                }
                if exact_restore_unverified
                    && (exact_pane_watched(&error) || remote_target_missing(&error))
                {
                    if exact_pane_watched(&error) {
                        let _ = actions.send(Action::Notify(hl_core::Notice {
                                level: hl_core::NoticeLevel::Info,
                                text: format!(
                                    "Shell on {} is already attached in another window; opened a new shell instead",
                                    host.describe()
                                ),
                            }));
                    }
                    ids = None;
                    resume_output_offset = None;
                    exact_restore_unverified = false;
                    continue;
                }
                if ids.is_some() && remote_target_missing(&error) {
                    let _ = actions.send(Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Warning,
                        text: format!(
                            "Remote pane on {} no longer exists; the remote mux may have restarted",
                            host.describe()
                        ),
                    }));
                    let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                    break;
                }
                if ids.is_none() && attach_mode && remote_attach_target_fatal(&error) {
                    let _ = actions.send(Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Warning,
                        text: format!("Could not attach on {}: {error}", host.describe()),
                    }));
                    let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                    break;
                }
                let fatal = ids.is_none() && fatal_remote_setup_error(&error);
                if ids.is_none() && !reported_error {
                    let _ = actions.send(Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Warning,
                        text: format!("Could not open shell on {}: {error}", host.describe()),
                    }));
                    reported_error = true;
                }
                if fatal {
                    let host = host.describe();
                    let text = format!(
                        "Remote host '{host}' could not be opened: {error}\r\nRun `hyperlattice hosts add {host} ssh://...` to configure it, or `hyperlattice hosts ls` to inspect existing hosts.\r\n"
                    );
                    let _ = actions.send(Action::Terminal(shell::Msg::Resync {
                        pane,
                        bytes: text.into_bytes(),
                        scrollback_complete: false,
                    }));
                    let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, Some(1))));
                    let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
                    break;
                }
                if ids.is_none() {
                    tokio::time::sleep(initial_connect_delay).await;
                    initial_connect_delay = (initial_connect_delay * 2).min(Duration::from_secs(2));
                } else {
                    tokio::time::sleep(reconnect_delay).await;
                    reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(2));
                }
                continue;
            }
        };
        if shared.closed() && shared.kill_requested() {
            claimed_local_panes()
                .lock()
                .unwrap()
                .remove(&connection.pane);
            let _ = client
                .request(Request::ClosePanes {
                    targets: vec![connection.pane.to_string()],
                    session: Some(connection.session.to_string()),
                })
                .await;
            break;
        }
        initial_connect_delay = Duration::from_millis(500);
        let connected_at = Instant::now();
        exact_restore_unverified = false;
        if ids.is_none() {
            ids = Some((connection.session.clone(), connection.pane.clone()));
        }
        let _ = actions.send(Action::Terminal(shell::Msg::MuxIdentity {
            pane,
            session: connection.session.to_string(),
            mux_pane: connection.pane.to_string(),
        }));
        shared.set_connection(connection.clone());
        if let Some(bytes) = baseline
            && !apply_remote_baseline(
                pane,
                bytes,
                baseline_delta,
                baseline_scrollback_complete,
                baseline_scrollback_generation,
                &actions,
                &flow,
            )
            .await
        {
            break;
        }
        let _ = actions.send(Action::Terminal(shell::Msg::Connection {
            pane,
            connection: shell::PaneConnection::Live,
        }));
        shared.mark_input_live();
        if attach_mode && !attach_hinted {
            attach_hinted = true;
            let _ = actions.send(Action::Notify(hl_core::Notice {
                level: hl_core::NoticeLevel::Hint,
                text: "Attached to a shared remote pane; closing this view detaches without stopping it".into(),
            }));
        }
        if let Some(status) = initial_status.and_then(|status| u32::try_from(status).ok()) {
            let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, Some(status))));
            let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
            break;
        }
        match watch_remote(
            pane,
            &connection,
            outputs,
            actions.clone(),
            Arc::clone(&flow),
            output_offset,
            &mut resume_output_offset,
        )
        .await
        {
            WatchOutcome::Ended => break,
            WatchOutcome::Disconnected => {
                shared.clear_connection(&client);
                if connected_at.elapsed() >= Duration::from_secs(10) {
                    reconnect_delay = Duration::from_millis(100);
                } else {
                    reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(2));
                    tokio::time::sleep(reconnect_delay).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_mux::model::{SessionInfo, WindowId, WindowInfo};
    use hl_mux::server::{NodeOptions, run_server, run_server_with_node};
    use hl_mux::wire::{CreatedSession, SpawnRequest};

    fn cached_node_report(name: &str, endpoint: &str, online: bool) -> crate::hosts::NodeReport {
        crate::hosts::NodeReport {
            name: name.into(),
            aliases: Vec::new(),
            endpoint: endpoint.into(),
            source: crate::node_config::NodeSource::Registry,
            auth_method: crate::node_config::NodeAuthMethod::Token,
            declared: None,
            speculative: false,
            online,
            node: online.then(|| Arc::new(hl_mux::model::NodeInfo::new(name))),
            sessions: online.then_some(0),
            panes: online.then_some(0),
            active_panes: online.then_some(0),
            memory_bytes: None,
            rtt_ms: online.then_some(1.0),
            error: (!online).then(|| "offline".into()),
            cached: false,
            probed_at: Some(chrono::Utc::now()),
        }
    }

    async fn blackhole_endpoint() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _socket = socket;
                    std::future::pending::<()>().await;
                });
            }
        });
        endpoint
    }

    fn median_ms(values: &mut [f64]) -> f64 {
        values.sort_by(|left, right| left.total_cmp(right));
        values[values.len() / 2]
    }

    async fn start_named_mux(
        temp: &tempfile::TempDir,
        directory: &str,
        node_name: &str,
        tags: Vec<String>,
    ) -> (String, String) {
        let root = temp.path().join(directory);
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server_with_node(
            root.clone(),
            4096,
            Default::default(),
            NodeOptions {
                name: Some(node_name.into()),
                tags,
            },
        ));
        let server_file = root.join("server.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !server_file.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "test mux did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let server: serde_json::Value =
            serde_json::from_slice(&std::fs::read(server_file).unwrap()).unwrap();
        (
            server["endpoint"].as_str().unwrap().to_owned(),
            server["token"].as_str().unwrap().to_owned(),
        )
    }

    #[test]
    fn auto_host_scoring_prefers_less_load_then_lower_latency() {
        let selected = best_auto_host(vec![
            (
                "busy-fast",
                AutoHostScore {
                    active_panes: 4,
                    speculative: 0,
                    latency_micros: 1,
                },
            ),
            (
                "idle-slow",
                AutoHostScore {
                    active_panes: 1,
                    speculative: 0,
                    latency_micros: 100_000,
                },
            ),
            (
                "idle-fast",
                AutoHostScore {
                    active_panes: 1,
                    speculative: 0,
                    latency_micros: 10_000,
                },
            ),
        ]);
        assert_eq!(selected, Some("idle-fast"));
    }

    #[test]
    fn auto_host_scoring_prefers_configured_nodes_for_equal_load() {
        let selected = best_auto_host(vec![
            (
                "discovered",
                AutoHostScore {
                    active_panes: 1,
                    latency_micros: 1_000,
                    speculative: 1,
                },
            ),
            (
                "configured",
                AutoHostScore {
                    active_panes: 1,
                    latency_micros: 1_000,
                    speculative: 0,
                },
            ),
        ]);
        assert_eq!(selected, Some("configured"));
    }

    #[test]
    fn auto_probe_budget_splits_the_deadline_across_waves() {
        assert_eq!(auto_probe_budget(1), Duration::from_secs(3));
        assert_eq!(auto_probe_budget(32), Duration::from_secs(3));
        assert_eq!(auto_probe_budget(33), Duration::from_millis(1500));
        assert_eq!(auto_probe_budget(64), Duration::from_millis(1500));
        assert_eq!(auto_probe_budget(65), Duration::from_secs(1));
        assert_eq!(auto_probe_budget(1024), Duration::from_millis(93));
    }

    #[test]
    fn dynamic_host_requirements_match_os_and_arch() {
        let status = hl_mux::wire::ServerStatus {
            version: "test".into(),
            capabilities: Vec::new(),
            node: None,
            pid: 1,
            endpoint: "tcp://localhost".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            sessions: 0,
            panes: 0,
            active_panes: Some(0),
            memory_bytes: None,
            resize_policy: None,
            started: chrono::Utc::now(),
            event_journal: None,
        };
        assert!(dynamic_requirements_match(
            &status.os,
            &status.arch,
            &["os:linux".into(), "arch:x86_64".into()]
        ));
        assert!(!dynamic_requirements_match(
            &status.os,
            &status.arch,
            &["os:macos".into()]
        ));
        assert!(!dynamic_requirements_match(
            &status.os,
            &status.arch,
            &["arch:aarch64".into()]
        ));
    }

    #[test]
    fn static_host_requirements_match_tags_and_repos() {
        let host = crate::hosts::RemoteHost {
            name: "builder".into(),
            endpoint: "ssh://builder.example.com".into(),
            tags: vec!["linux".into(), "gpu".into()],
            repos: vec!["hyperlattice".into()],
            engine_endpoint: None,
            token: None,
            tailscale: false,
        };
        let target = crate::hosts::NodePlacementTarget {
            host,
            aliases: Vec::new(),
            source: crate::node_config::NodeSource::Registry,
            auth_method: crate::node_config::NodeAuthMethod::Token,
            declared: None,
            speculative: false,
            pre_error: None,
        };
        assert!(
            static_requirement_mismatches(
                &target,
                &["tag:linux".into(), "repo:hyperlattice".into()]
            )
            .is_empty()
        );
        assert!(!static_requirement_mismatches(&target, &["tag:macos".into()]).is_empty());
        assert!(!static_requirement_mismatches(&target, &["repo:other".into()]).is_empty());
        assert_eq!(
            static_requirement_mismatches(
                &target,
                &[
                    "tag:macos".into(),
                    "repo:other".into(),
                    "provider:codex".into(),
                ]
            ),
            vec!["tag:macos", "repo:other", "provider:codex"]
        );
    }

    #[tokio::test]
    async fn auto_selection_without_hosts_is_actionable() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let error = match select_auto_host(&paths, &[]).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("auto selection without hosts unexpectedly succeeded"),
        };
        assert!(
            error.contains("hyperlattice nodes init") || error.contains("hyperlattice hosts add")
        );
    }

    #[tokio::test]
    async fn auto_probe_uses_declared_capabilities_and_concurrency_limits() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server_with_node(
            root.clone(),
            4096,
            Default::default(),
            NodeOptions {
                name: Some("static-builder".into()),
                tags: vec!["gpu".into()],
            },
        ));
        let server_file = root.join("server.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !server_file.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "test mux did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let server: serde_json::Value =
            serde_json::from_slice(&std::fs::read(server_file).unwrap()).unwrap();
        let declared = crate::node_config::DeclaredNodeCapabilities {
            tags: vec!["gpu".into()],
            os: None,
            arch: None,
            repositories: vec!["hyperlattice/hyperlattice".into()],
            providers: vec!["codex".into()],
            max_concurrency: Some(1),
        };
        let target = crate::hosts::NodePlacementTarget {
            host: crate::hosts::RemoteHost {
                name: "builder".into(),
                endpoint: server["endpoint"].as_str().unwrap().into(),
                tags: declared.tags.clone(),
                repos: declared.repositories.clone(),
                engine_endpoint: None,
                token: Some(server["token"].as_str().unwrap().into()),
                tailscale: false,
            },
            aliases: Vec::new(),
            source: crate::node_config::NodeSource::Static,
            auth_method: crate::node_config::NodeAuthMethod::TokenEnv,
            declared: Some(declared),
            speculative: false,
            pre_error: None,
        };
        let requirements = vec![
            "tag:gpu".into(),
            "repo:hyperlattice/hyperlattice".into(),
            "provider:codex".into(),
            format!("os:{}", std::env::consts::OS),
            format!("arch:{}", std::env::consts::ARCH),
        ];
        assert!(static_requirement_mismatches(&target, &requirements).is_empty());
        let outcome = probe_auto_host(target.clone(), &requirements).await;
        let AutoProbeOutcome::Candidate(name, _, client) = outcome else {
            panic!("static builder was not an automatic-placement candidate");
        };
        assert_eq!(name, "builder");

        create_sleep_session(&client, "occupies-capacity").await;
        assert!(matches!(
            probe_auto_host(target.clone(), &[]).await,
            AutoProbeOutcome::AtCapacity { .. }
        ));

        let mut broken = target.clone();
        broken.pre_error = Some("missing token env".into());
        assert!(matches!(
            probe_auto_host(broken, &[]).await,
            AutoProbeOutcome::Misconfigured { .. }
        ));
    }

    #[tokio::test]
    async fn auto_selection_uses_fresh_placement_cache() {
        let temp = tempfile::tempdir().unwrap();
        let (endpoint, token) =
            start_named_mux(&temp, "mux", "cached-builder", vec!["gpu".into()]).await;
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let hosts = vec![
            crate::hosts::RemoteHost {
                name: "builder".into(),
                endpoint: endpoint.clone(),
                tags: vec!["gpu".into()],
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some(token),
                tailscale: false,
            },
            crate::hosts::RemoteHost {
                name: "stalled".into(),
                endpoint: "tcp://192.0.2.1:7411".into(),
                tags: vec!["gpu".into()],
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some("token".into()),
                tailscale: false,
            },
        ];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();
        crate::hosts::write_node_cache(
            &paths,
            &[
                cached_node_report("builder", &endpoint, true),
                cached_node_report("stalled", "tcp://192.0.2.1:7411", false),
            ],
        )
        .unwrap();

        let started = std::time::Instant::now();
        let selection = select_auto_host(&paths, &[]).await.unwrap();
        assert_eq!(selection.name, "builder");
        assert!(selection.cached);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cached selection took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn auto_selection_overlaps_slow_cache_validation_with_live_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let (endpoint, token) =
            start_named_mux(&temp, "mux", "cache-overlap-builder", Vec::new()).await;
        let stalled_endpoint = blackhole_endpoint().await;
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&vec![
                crate::hosts::RemoteHost {
                    name: "builder".into(),
                    endpoint: endpoint.clone(),
                    tags: Vec::new(),
                    repos: Vec::new(),
                    engine_endpoint: None,
                    token: Some(token),
                    tailscale: false,
                },
                crate::hosts::RemoteHost {
                    name: "stalled".into(),
                    endpoint: stalled_endpoint.clone(),
                    tags: Vec::new(),
                    repos: Vec::new(),
                    engine_endpoint: None,
                    token: Some("token".into()),
                    tailscale: false,
                },
            ])
            .unwrap(),
        )
        .unwrap();
        let mut builder_report = cached_node_report("builder", &endpoint, true);
        builder_report.active_panes = Some(1);
        crate::hosts::write_node_cache(
            &paths,
            &[
                builder_report,
                cached_node_report("stalled", &stalled_endpoint, true),
            ],
        )
        .unwrap();

        let started = std::time::Instant::now();
        let selection = select_auto_host(&paths, &[]).await.unwrap();
        assert_eq!(selection.name, "builder");
        assert!(!selection.cached);
        assert!(
            started.elapsed() < Duration::from_millis(4500),
            "cache validation and live fallback did not overlap: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn auto_selection_falls_back_for_stale_or_incomplete_placement_cache() {
        let temp = tempfile::tempdir().unwrap();
        let (endpoint, token) =
            start_named_mux(&temp, "mux", "cache-fallback-builder", Vec::new()).await;
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&vec![crate::hosts::RemoteHost {
                name: "builder".into(),
                endpoint: endpoint.clone(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some(token),
                tailscale: false,
            }])
            .unwrap(),
        )
        .unwrap();

        let mut report = cached_node_report("builder", &endpoint, true);
        crate::hosts::write_node_cache(&paths, std::slice::from_ref(&report)).unwrap();
        assert!(select_auto_host(&paths, &[]).await.unwrap().cached);

        report.probed_at = Some(
            chrono::Utc::now()
                - chrono::Duration::seconds(AUTO_PLACEMENT_CACHE_MAX_AGE_SECONDS + 1),
        );
        crate::hosts::write_node_cache(&paths, std::slice::from_ref(&report)).unwrap();
        let selection = select_auto_host(&paths, &[]).await.unwrap();
        assert_eq!(selection.name, "builder");
        assert!(!selection.cached);

        crate::hosts::write_node_cache(&paths, &[]).unwrap();
        let selection = select_auto_host(&paths, &[]).await.unwrap();
        assert_eq!(selection.name, "builder");
        assert!(!selection.cached);
    }

    #[tokio::test]
    #[ignore = "benchmark; run explicitly"]
    async fn auto_selection_cached_placement_benchmark() {
        let temp = tempfile::tempdir().unwrap();
        let (endpoint, token) = start_named_mux(&temp, "mux", "bench-builder", Vec::new()).await;
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let stalled_endpoint = blackhole_endpoint().await;
        let hosts = vec![
            crate::hosts::RemoteHost {
                name: "builder".into(),
                endpoint: endpoint.clone(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some(token),
                tailscale: false,
            },
            crate::hosts::RemoteHost {
                name: "stalled".into(),
                endpoint: stalled_endpoint.clone(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some("token".into()),
                tailscale: false,
            },
        ];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();
        crate::hosts::write_node_cache(
            &paths,
            &[
                cached_node_report("builder", &endpoint, true),
                cached_node_report("stalled", &stalled_endpoint, false),
            ],
        )
        .unwrap();

        let mut cached_ms = Vec::new();
        for _ in 0..10 {
            let started = std::time::Instant::now();
            let selection = select_auto_host(&paths, &[]).await.unwrap();
            assert!(selection.cached);
            cached_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        std::fs::remove_file(paths.data.join("node-cache.bin")).unwrap();
        let mut live_ms = Vec::new();
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let selection = select_auto_host(&paths, &[]).await.unwrap();
            assert!(!selection.cached);
            live_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        let cached_median_ms = median_ms(&mut cached_ms);
        let live_median_ms = median_ms(&mut live_ms);
        eprintln!(
            "placement-cache-bench degraded cached-median-ms={cached_median_ms:.3} live-median-ms={live_median_ms:.3} speedup={:.2}x",
            live_median_ms / cached_median_ms
        );

        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts[..1]).unwrap(),
        )
        .unwrap();
        crate::hosts::write_node_cache(&paths, &[cached_node_report("builder", &endpoint, true)])
            .unwrap();
        let mut healthy_cached_ms = Vec::new();
        for _ in 0..10 {
            let started = std::time::Instant::now();
            let selection = select_auto_host(&paths, &[]).await.unwrap();
            assert!(selection.cached);
            healthy_cached_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        std::fs::remove_file(paths.data.join("node-cache.bin")).unwrap();
        let mut healthy_live_ms = Vec::new();
        for _ in 0..10 {
            let started = std::time::Instant::now();
            let selection = select_auto_host(&paths, &[]).await.unwrap();
            assert!(!selection.cached);
            healthy_live_ms.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        let healthy_cached_median_ms = median_ms(&mut healthy_cached_ms);
        let healthy_live_median_ms = median_ms(&mut healthy_live_ms);
        eprintln!(
            "placement-cache-bench healthy cached-median-ms={healthy_cached_median_ms:.3} live-median-ms={healthy_live_median_ms:.3} speedup={:.2}x",
            healthy_live_median_ms / healthy_cached_median_ms
        );
    }

    #[tokio::test]
    async fn automatic_selection_inputs_skip_static_plan_details() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let hosts = vec![
            crate::hosts::RemoteHost {
                name: "cpu-only".into(),
                endpoint: "tcp://127.0.0.1:1".into(),
                tags: vec!["cpu".into()],
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some("token".into()),
                tailscale: false,
            },
            crate::hosts::RemoteHost {
                name: "gpu-builder".into(),
                endpoint: "tcp://127.0.0.1:2".into(),
                tags: vec!["gpu".into()],
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some("token".into()),
                tailscale: false,
            },
        ];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();
        let requirements = vec!["tag:gpu".to_owned()];

        let selection = automatic_placement_inputs(&paths, &requirements, false)
            .await
            .unwrap();
        assert_eq!(selection.matched.len(), 1);
        assert!(selection.statically_filtered.is_empty());

        let plan = automatic_placement_inputs(&paths, &requirements, true)
            .await
            .unwrap();
        assert_eq!(plan.matched.len(), 1);
        assert_eq!(plan.statically_filtered.len(), 1);
        assert_eq!(plan.statically_filtered[0].name, "cpu-only");
        assert_eq!(plan.statically_filtered[0].mismatches, "tag:gpu");
    }

    #[tokio::test]
    async fn auto_selection_rejects_unmatched_static_requirements() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let hosts = vec![crate::hosts::RemoteHost {
            name: "local".into(),
            endpoint: "ssh://localhost/127.0.0.1:7411".into(),
            tags: vec!["linux".into()],
            repos: vec!["hyperlattice".into()],
            engine_endpoint: None,
            token: None,
            tailscale: false,
        }];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();
        let error = match select_auto_host(&paths, &["tag:gpu".into()]).await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("unmatched auto selection unexpectedly succeeded"),
        };
        assert!(
            error.contains("no static, registered, or discovered host matches"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    #[ignore = "requires local sshd and hyperlattice installed in ~/.local/bin"]
    async fn auto_selects_registered_local_host() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let hosts = vec![crate::hosts::RemoteHost {
            name: "local".into(),
            endpoint: "ssh://localhost/127.0.0.1:7411".into(),
            tags: vec!["linux".into()],
            repos: vec!["hyperlattice".into()],
            engine_endpoint: None,
            token: None,
            tailscale: false,
        }];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();
        assert_eq!(
            select_auto_host(
                &paths,
                &[
                    "tag:linux".into(),
                    "repo:hyperlattice".into(),
                    "os:linux".into(),
                    "arch:x86_64".into(),
                ]
            )
            .await
            .unwrap()
            .name,
            "local"
        );
    }

    #[tokio::test]
    async fn automatic_placement_plan_shows_statically_filtered_hosts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let hosts = vec![crate::hosts::RemoteHost {
            name: "linux-builder".into(),
            endpoint: "tcp://127.0.0.1:1".into(),
            tags: vec!["linux".into()],
            repos: Vec::new(),
            engine_endpoint: None,
            token: None,
            tailscale: false,
        }];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();

        let plan = automatic_placement_plan(&paths, &["tag:gpu".into()])
            .await
            .unwrap();
        assert_eq!(plan.selected, None);
        assert_eq!(plan.rows.len(), 1);
        assert_eq!(plan.rows[0].name, "linux-builder");
        assert_eq!(plan.rows[0].result, "filtered");
        assert_eq!(plan.rows[0].detail, "does not match tag:gpu");
        let table = auto_placement_plan_table(&plan.rows);
        assert!(table[0].contains("RESULT"));
        assert!(table[1].contains("filtered"));
    }

    #[tokio::test]
    async fn automatic_placement_plan_ignores_selection_cache_for_live_breakdowns() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stalled_endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (mut reader, mut writer) = socket.into_split();
                    let Ok(Some(hello)) = hl_mux::wire::read_frame(&mut reader).await else {
                        return;
                    };
                    if hello.kind != hl_mux::wire::FRAME_HELLO {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    let Ok(frame) = hl_mux::wire::Frame::json(
                        hl_mux::wire::FRAME_HELLO_OK,
                        &hl_mux::wire::HelloOk {
                            protocol: hl_mux::model::PROTOCOL_VERSION,
                            server: "stalling-test-mux".into(),
                            capabilities: Vec::new(),
                        },
                    ) else {
                        return;
                    };
                    if hl_mux::wire::write_frame(&mut writer, &frame).await.is_ok() {
                        std::future::pending::<()>().await;
                    }
                });
            }
        });
        let hosts = vec![
            crate::hosts::RemoteHost {
                name: "stalled".into(),
                endpoint: stalled_endpoint.clone(),
                tags: vec!["gpu".into()],
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some("token".into()),
                tailscale: false,
            },
            crate::hosts::RemoteHost {
                name: "cpu-only".into(),
                endpoint: "tcp://127.0.0.1:1".into(),
                tags: vec!["cpu".into()],
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some("token".into()),
                tailscale: false,
            },
        ];
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&hosts).unwrap(),
        )
        .unwrap();
        crate::hosts::write_node_cache(
            &paths,
            &[
                cached_node_report("stalled", &stalled_endpoint, true),
                cached_node_report("cpu-only", "tcp://127.0.0.1:1", true),
            ],
        )
        .unwrap();

        let plan = automatic_placement_plan(&paths, &["tag:gpu".into()])
            .await
            .unwrap();
        let stalled = plan
            .rows
            .iter()
            .find(|row| row.name == "stalled")
            .expect("stalled row exists");
        assert_eq!(stalled.result, "timeout");
        let filtered = plan
            .rows
            .iter()
            .find(|row| row.name == "cpu-only")
            .expect("filtered row exists");
        assert_eq!(filtered.result, "filtered");
    }

    #[test]
    fn automatic_placement_failure_names_rejection_reasons() {
        let incompatible = vec!["builder(macos/aarch64)".to_owned()];
        let at_capacity = vec!["gpu-one(8/8)".to_owned()];
        let misconfigured = vec!["broken(missing token env)".to_owned()];
        let unreachable = vec![
            "lost(probe timeout)".to_owned(),
            "offline-builder".to_owned(),
        ];
        let error = automatic_placement_failure(
            &["tag:gpu".to_owned()],
            &incompatible,
            &at_capacity,
            &misconfigured,
            &unreachable,
        );
        assert_eq!(
            error,
            "no reachable host matches tag:gpu; os/arch mismatch: builder(macos/aarch64); at capacity: gpu-one(8/8); misconfigured: broken(missing token env); unreachable: lost(probe timeout), offline-builder (run `hyperlattice nodes plan --require tag:gpu` for a placement breakdown)"
        );
    }

    #[test]
    fn automatic_placement_plan_command_quotes_requirements_for_copying() {
        let command = automatic_placement_plan_command(&[
            "tag:gpu".into(),
            "repo:owner/repo".into(),
            "provider:two words".into(),
            "tag:it's".into(),
        ]);
        assert_eq!(
            command,
            "hyperlattice nodes plan --require tag:gpu --require repo:owner/repo --require 'provider:two words' --require 'tag:it'\\''s'"
        );
    }

    #[test]
    fn automatic_placement_failure_summarizes_unreachable_hosts() {
        let unreachable = vec![
            "one".to_owned(),
            "two".to_owned(),
            "three".to_owned(),
            "four".to_owned(),
            "five".to_owned(),
        ];
        let error = automatic_placement_failure(&[], &[], &[], &[], &unreachable);
        assert!(
            error.contains("(one, two, three, four, +1 more)"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn insignificant_latency_changes_do_not_repaint() {
        assert!(latency_update_needed(None, 10));
        assert!(!latency_update_needed(Some(100), 105));
        assert!(latency_update_needed(Some(100), 110));
        assert!(latency_update_needed(Some(10), 15));
    }

    #[test]
    fn ping_interval_adapts_to_slow_links_with_bounds() {
        assert_eq!(
            adaptive_ping_interval(Duration::from_millis(10)),
            Duration::from_secs(1)
        );
        assert_eq!(
            adaptive_ping_interval(Duration::from_millis(200)),
            Duration::from_millis(2500)
        );
        assert_eq!(
            adaptive_ping_interval(Duration::from_secs(2)),
            Duration::from_secs(5)
        );
    }

    #[test]
    fn ping_timeout_adapts_to_slow_links_with_bounds() {
        assert_eq!(
            adaptive_ping_timeout(Duration::from_millis(10)),
            Duration::from_secs(3)
        );
        assert_eq!(
            adaptive_ping_timeout(Duration::from_secs(4)),
            Duration::from_secs(13)
        );
        assert_eq!(
            adaptive_ping_timeout(Duration::from_secs(30)),
            Duration::from_secs(15)
        );
    }

    #[test]
    fn remote_resize_tracking_deduplicates_unchanged_sizes() {
        let shared = RemoteShared::new(24, 80);
        assert!(shared.resize(24, 80));
        shared.mark_size_applied_if_current(24, 80);
        assert!(!shared.resize(24, 80));
        assert!(shared.resize(25, 80));
        shared.mark_size_applied_if_current(24, 80);
        assert_eq!(shared.applied_size(), None);
        shared.mark_size_applied_if_current(25, 80);
        assert_eq!(shared.applied_size(), Some((25, 80)));
    }

    #[tokio::test]
    #[ignore = "requires local sshd and hyperlattice installed in ~/.local/bin"]
    async fn remote_ssh_clients_are_shared_for_one_host() {
        let endpoint = "ssh://localhost/127.0.0.1:7411";
        let first = connect_ssh_shared(endpoint).await.unwrap();
        let second = connect_ssh_shared(endpoint).await.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

    async fn tcp_test_host(temp: &tempfile::TempDir, name: &str) -> crate::hosts::RemoteHost {
        let root = temp.path().join(name);
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server(root.clone(), 4096));
        let server_file = root.join("server.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !server_file.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "test mux did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let server: serde_json::Value =
            serde_json::from_slice(&std::fs::read(server_file).unwrap()).unwrap();
        crate::hosts::RemoteHost {
            name: name.into(),
            endpoint: server["endpoint"].as_str().unwrap().into(),
            tags: Vec::new(),
            repos: Vec::new(),
            engine_endpoint: None,
            token: Some(server["token"].as_str().unwrap().into()),
            tailscale: false,
        }
    }

    #[tokio::test]
    async fn remote_host_clients_are_reused_and_expire_when_idle() {
        let temp = tempfile::tempdir().unwrap();
        let host = tcp_test_host(&temp, "pooled-mux").await;
        let idle_timeout = Duration::from_millis(100);

        let first = connect_host_shared_with_idle_timeout(&host, idle_timeout)
            .await
            .unwrap();
        let reused = connect_host_shared_with_idle_timeout(&host, idle_timeout)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &reused));
        let first_weak = Arc::downgrade(&first);

        drop(reused);
        tokio::time::sleep(idle_timeout + Duration::from_millis(50)).await;
        let active = connect_host_shared_with_idle_timeout(&host, idle_timeout)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &active));

        drop(first);
        drop(active);
        tokio::time::sleep(idle_timeout + Duration::from_millis(50)).await;
        let replacement = connect_host_shared_with_idle_timeout(&host, idle_timeout)
            .await
            .unwrap();
        assert!(replacement.connected());
        assert!(first_weak.upgrade().is_none());
    }

    #[tokio::test]
    async fn remote_host_client_pool_keys_include_the_authentication_token() {
        let temp = tempfile::tempdir().unwrap();
        let host = tcp_test_host(&temp, "token-keyed-mux").await;
        connect_host_shared_with_idle_timeout(&host, Duration::from_secs(60))
            .await
            .unwrap();

        let mut wrong_token = host.clone();
        wrong_token.token = Some("wrong-token".into());
        assert!(
            connect_host_shared_with_idle_timeout(&wrong_token, Duration::from_secs(60))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn unregistered_remote_host_fails_visibly_instead_of_retrying_forever() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        remote_shell_task(
            pane,
            ShellHost::Remote("missing-builder".into()),
            Vec::new(),
            None,
            None,
            actions,
            paths,
            Arc::new(RemoteShared::new(24, 80)),
            Arc::new(ShellFlow::new()),
            2000,
        )
        .await;

        let mut terminal_error = None;
        let mut exit_status = None;
        let mut drained = false;
        while let Some(action) = received.recv().await {
            match action {
                Action::Terminal(shell::Msg::Resync { bytes, .. }) => {
                    terminal_error = Some(String::from_utf8_lossy(&bytes).into_owned());
                }
                Action::Terminal(shell::Msg::Exited(_, status)) => exit_status = status,
                Action::Terminal(shell::Msg::Drained(_)) => drained = true,
                _ => {}
            }
        }
        let terminal_error = terminal_error.expect("missing inline terminal error");
        assert!(terminal_error.contains("missing-builder"));
        assert!(terminal_error.contains("hyperlattice hosts add"));
        assert_eq!(exit_status, Some(1));
        assert!(drained);
    }

    fn sleep_spawn() -> SpawnRequest {
        SpawnRequest {
            argv: vec!["sleep".into(), "30".into()],
            cwd: None,
            keep_open: true,
            resume: false,
            shell: None,
            shell_none: true,
            interactive: false,
            env: Vec::new(),
            label: None,
            scrollback: Some(0),
            rows: None,
            cols: None,
            stream_output: false,
        }
    }

    async fn create_sleep_session(client: &MuxClient, label: &str) -> CreatedSession {
        create_test_session(client, label, sleep_spawn()).await
    }

    async fn create_test_session(
        client: &MuxClient,
        label: &str,
        spawn: SpawnRequest,
    ) -> CreatedSession {
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(label.into()),
                window_label: None,
                spawn,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        created
    }

    #[test]
    fn persisted_mux_identity_requires_well_formed_ids() {
        let session = "session:00000000-0000-0000-0000-000000000001".to_owned();
        let pane = "pane:00000000-0000-0000-0000-000000000002".to_owned();
        assert!(parse_persisted_mux_identity(session.clone(), pane.clone()).is_some());
        assert!(parse_persisted_mux_identity(session.clone(), "pane:not-an-id".into()).is_none());
        assert!(parse_persisted_mux_identity("session:not-an-id".into(), pane).is_none());
    }

    #[test]
    fn attach_pane_targets_select_exact_short_or_suffix_pane_ids() {
        let focused = PaneId::new();
        let other = PaneId::new();
        let inspection = SessionInspection {
            session: SessionInfo {
                id: hl_mux::model::SessionId::new(),
                label: None,
                windows: 1,
                panes: 2,
                pane_ids: vec![focused.clone(), other.clone()],
            },
            active_window: None,
            windows: vec![WindowInfo {
                id: WindowId::new(),
                label: None,
                active: true,
                focused_pane: Some(focused.clone()),
                panes: vec![focused.clone(), other.clone()],
            }],
            panes: Vec::new(),
        };
        assert_eq!(select_attach_pane(&inspection, "session").unwrap(), focused);
        assert_eq!(
            select_attach_pane(&inspection, &format!("session/{}", other.short())).unwrap(),
            other
        );
        assert_eq!(
            select_attach_pane(&inspection, &format!("/{}", other.suffix())).unwrap(),
            other
        );
        assert!(
            select_attach_pane(&inspection, "session//extra")
                .unwrap_err()
                .to_string()
                .contains("invalid remote pane target")
        );
    }

    #[test]
    fn recognizes_missing_remote_session_or_pane_errors() {
        assert!(remote_target_missing(&eyre::eyre!("pane not found: p-1")));
        assert!(remote_target_missing(&eyre::eyre!(
            "session not found: s-1"
        )));
        assert!(!remote_target_missing(&eyre::eyre!(
            "mux server disconnected"
        )));
    }

    #[tokio::test]
    async fn attach_existing_remote_session_detaches_without_closing_the_pane() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server(root.clone(), 4096));
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break Arc::new(client);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some("attach-test".into()),
                window_label: None,
                spawn: SpawnRequest {
                    argv: vec!["sleep".into(), "30".into()],
                    cwd: None,
                    keep_open: true,
                    resume: false,
                    shell: None,
                    shell_none: true,
                    interactive: false,
                    env: Vec::new(),
                    label: None,
                    scrollback: Some(0),
                    rows: None,
                    cols: None,
                    stream_output: true,
                },
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().to_path_buf(),
        };

        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let mut remote = open_remote_shell(
            pane,
            ShellHost::Remote("local@".to_owned()),
            Vec::new(),
            None,
            None,
            24,
            80,
            0,
            actions,
            paths,
            8,
            Arc::new(ShellFlow::new()),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let Some(action) = received.recv().await else {
                panic!("remote shell actions closed before attach");
            };
            if matches!(
                action,
                Action::Terminal(shell::Msg::Connection {
                    connection: shell::PaneConnection::Live,
                    ..
                })
            ) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "remote session did not attach"
            );
        }
        remote.close();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let Response::Session(inspection) = client
            .request(Request::InspectSession {
                target: created.session_id.to_string(),
                since_revision: None,
            })
            .await
            .unwrap()
        else {
            panic!("attached session disappeared after detach");
        };
        assert_eq!(inspection.session.id, created.session_id);
        assert_eq!(inspection.panes.len(), 1);
        assert!(matches!(inspection.panes[0].status, PaneStatus::Running));
    }

    async fn wait_for_mux_identity(
        received: &mut tokio::sync::mpsc::UnboundedReceiver<Action>,
        pane: shell::PaneId,
    ) -> (String, String) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for mux identity"
            );
            let action = tokio::time::timeout(Duration::from_secs(1), received.recv())
                .await
                .ok()
                .flatten()
                .expect("remote shell actions closed before mux identity");
            if let Action::Terminal(shell::Msg::MuxIdentity {
                pane: id,
                session,
                mux_pane,
            }) = action
                && id == pane
            {
                return (session, mux_pane);
            }
        }
    }

    async fn local_test_mux(temp: &tempfile::TempDir) -> (Arc<MuxClient>, Paths) {
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server(root.clone(), 4096));
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break Arc::new(client);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().to_path_buf(),
        };
        (client, paths)
    }

    #[tokio::test]
    async fn remote_shell_spawn_retains_configured_scrollback() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server_with_node(
            root.clone(),
            4096,
            Default::default(),
            NodeOptions::default(),
        ));
        let server_file = root.join("server.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !server_file.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "test mux did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let server: serde_json::Value =
            serde_json::from_slice(&std::fs::read(server_file).unwrap()).unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_vec(&vec![crate::hosts::RemoteHost {
                name: "builder".into(),
                endpoint: server["endpoint"].as_str().unwrap().into(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
                token: Some(server["token"].as_str().unwrap().into()),
                tailscale: false,
            }])
            .unwrap(),
        )
        .unwrap();
        let client = MuxClient::connect_root(&root, false).await.unwrap();

        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let mut remote = open_remote_shell(
            pane,
            ShellHost::Remote("builder".into()),
            Vec::new(),
            None,
            None,
            24,
            80,
            100,
            actions,
            paths,
            8,
            Arc::new(ShellFlow::new()),
        );
        let (session, mux_pane) = wait_for_mux_identity(&mut received, pane).await;
        client
            .request(Request::Input {
                pane: mux_pane.clone(),
                session: Some(session.clone()),
                data_base64: base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    b"i=0; while [ $i -lt 80 ]; do echo REMOTE_SCROLLBACK_$i; i=$((i+1)); done\n",
                ),
            })
            .await
            .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let Response::Capture(capture) = client
                .request(Request::Capture {
                    pane: Some(mux_pane.clone()),
                    session: Some(session.clone()),
                    window: None,
                    format: hl_mux::model::CaptureFormat::Text,
                    trim: false,
                    unwrap: false,
                    since_revision: None,
                    lines: None,
                })
                .await
                .unwrap()
            else {
                panic!("unexpected capture response");
            };
            let bytes = capture.decode_bytes().unwrap();
            let text = String::from_utf8_lossy(&bytes);
            if text.contains("REMOTE_SCROLLBACK_79") {
                assert!(
                    text.contains("REMOTE_SCROLLBACK_0"),
                    "remote shell spawn did not retain configured scrollback"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "remote shell output did not finish"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        remote.close();
    }

    #[tokio::test]
    async fn exact_restore_streams_the_same_mux_pane() {
        let temp = tempfile::tempdir().unwrap();
        let (client, paths) = local_test_mux(&temp).await;
        let created = create_sleep_session(&client, LOCAL_SESSION_LABEL).await;
        let original_session = created.session_id.to_string();
        let original_pane = created.pane_ids[0].to_string();

        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let mut remote = open_remote_shell(
            pane,
            ShellHost::Local,
            Vec::new(),
            None,
            Some((original_session.clone(), original_pane.clone())),
            24,
            80,
            0,
            actions,
            paths,
            8,
            Arc::new(ShellFlow::new()),
        );
        assert_eq!(
            wait_for_mux_identity(&mut received, pane).await,
            (original_session, original_pane)
        );
        let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap()
        else {
            panic!("unexpected session list response");
        };
        assert_eq!(sessions.len(), 1, "exact restore created a replacement");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let action = tokio::time::timeout(Duration::from_secs(1), received.recv())
                .await
                .ok()
                .flatten()
                .expect("remote shell actions closed before scrollback generation");
            if matches!(
                action,
                Action::Terminal(shell::Msg::ScrollbackGeneration { pane: id, .. }) if id == pane
            ) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "exact restore did not receive scrollback generation metadata"
            );
        }
        remote.close();
    }

    #[tokio::test]
    async fn exact_restore_streams_output_after_reattach() {
        let temp = tempfile::tempdir().unwrap();
        let (client, paths) = local_test_mux(&temp).await;
        let mut spawn = sleep_spawn();
        spawn.argv = vec!["/bin/sh".into()];
        let created = create_test_session(&client, LOCAL_SESSION_LABEL, spawn).await;
        let original_session = created.session_id.to_string();
        let original_pane = created.pane_ids[0].to_string();

        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let mut remote = open_remote_shell(
            pane,
            ShellHost::Local,
            Vec::new(),
            None,
            Some((original_session.clone(), original_pane.clone())),
            24,
            80,
            0,
            actions,
            paths,
            8,
            Arc::new(ShellFlow::new()),
        );
        assert_eq!(
            wait_for_mux_identity(&mut received, pane).await,
            (original_session.clone(), original_pane.clone())
        );
        client
            .request(Request::Input {
                pane: original_pane,
                session: Some(original_session),
                data_base64: base64::Engine::encode(
                    &base64::engine::general_purpose::STANDARD,
                    b"echo EXACT_STREAM_$((20+22))\n",
                ),
            })
            .await
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while !seen {
            let action = tokio::time::timeout(Duration::from_secs(1), received.recv())
                .await
                .ok()
                .flatten()
                .expect("remote shell actions closed before streamed output");
            if let Action::Terminal(shell::Msg::Output { bytes, .. }) = action {
                seen |= String::from_utf8_lossy(&bytes).contains("EXACT_STREAM_42");
            }
            assert!(
                std::time::Instant::now() < deadline,
                "exact restore did not stream live pane output"
            );
        }
        remote.close();
    }

    #[tokio::test]
    async fn exact_restore_does_not_steal_a_pane_watched_by_another_client() {
        let temp = tempfile::tempdir().unwrap();
        let (client, paths) = local_test_mux(&temp).await;
        let created = create_sleep_session(&client, LOCAL_SESSION_LABEL).await;
        let original_session = created.session_id.to_string();
        let original_pane = created.pane_ids[0].to_string();
        let watcher_outputs = client.outputs();
        watcher_outputs.set_pane(&original_pane);
        let Response::Capture(_) = client
            .request(Request::StreamPane {
                pane: original_pane.clone(),
                session: Some(original_session.clone()),
                rows: None,
                cols: None,
                compressed: true,
                since_output_offset: None,
                after: None,
                require_unwatched: false,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected watcher stream response");
        };
        let Response::Pane(info) = client
            .request(Request::InspectPane {
                target: original_pane.clone(),
                session: Some(original_session.clone()),
                since_revision: None,
            })
            .await
            .unwrap()
        else {
            panic!("unexpected inspect response");
        };
        assert_eq!(info.output_subscribers, 1);

        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let mut remote = open_remote_shell(
            pane,
            ShellHost::Local,
            Vec::new(),
            None,
            Some((original_session.clone(), original_pane.clone())),
            24,
            80,
            0,
            actions,
            paths,
            8,
            Arc::new(ShellFlow::new()),
        );
        let (session, restored_pane) = wait_for_mux_identity(&mut received, pane).await;
        assert_ne!(
            (session, restored_pane),
            (original_session, original_pane),
            "exact restore stole the watched pane"
        );
        let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap()
        else {
            panic!("unexpected session list response");
        };
        assert_eq!(
            sessions.len(),
            2,
            "watched pane did not fall back to a new shell"
        );
        remote.close();
        drop(watcher_outputs);
    }

    #[tokio::test]
    async fn missing_exact_restore_falls_back_to_a_new_shell() {
        let temp = tempfile::tempdir().unwrap();
        let (client, paths) = local_test_mux(&temp).await;
        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let mut remote = open_remote_shell(
            pane,
            ShellHost::Local,
            Vec::new(),
            None,
            Some(("session:missing".into(), "pane:missing".into())),
            24,
            80,
            0,
            actions,
            paths,
            8,
            Arc::new(ShellFlow::new()),
        );
        let (session, restored_pane) = wait_for_mux_identity(&mut received, pane).await;
        assert_ne!(session, "session:missing");
        assert_ne!(restored_pane, "pane:missing");
        let Response::Sessions(sessions) = client.request(Request::ListSessions).await.unwrap()
        else {
            panic!("unexpected session list response");
        };
        assert_eq!(sessions.len(), 1);
        remote.close();
    }

    #[tokio::test]
    async fn ambiguous_single_host_attach_exits_with_a_session_choice_error() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(run_server(root.clone(), 4096));
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        create_sleep_session(&client, "one").await;
        create_sleep_session(&client, "two").await;
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().to_path_buf(),
        };
        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let task = tokio::spawn(remote_shell_task(
            pane,
            ShellHost::Remote("local@".into()),
            Vec::new(),
            None,
            None,
            actions,
            paths,
            Arc::new(RemoteShared::new(24, 80)),
            Arc::new(ShellFlow::new()),
            0,
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut saw_choice_error = false;
        loop {
            let Some(action) = received.recv().await else {
                panic!("remote shell actions closed before exit");
            };
            if let Action::Notify(notice) = &action {
                saw_choice_error |= notice.text.contains("specify a session")
                    && notice.text.contains("one")
                    && notice.text.contains("two");
            }
            if matches!(action, Action::Terminal(shell::Msg::Exited(id, None)) if id == pane) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "ambiguous remote attach did not exit"
            );
        }
        assert!(saw_choice_error, "missing session-choice error");
        task.await.unwrap();
    }

    #[tokio::test]
    async fn congested_output_resynchronizes_instead_of_blocking_the_remote_shell() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        tokio::spawn(run_server(root.clone(), 4096));
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break Arc::new(client);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let outputs = client.outputs();
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some("remote-resync-test".into()),
                window_label: None,
                spawn: SpawnRequest {
                    argv: vec![
                        "python3".into(),
                        "-c".into(),
                        "import sys;sys.stdout.write('congested remote output line \\n'*32768);sys.stdout.write('REMOTE_RESYNC_DONE\\n')".into(),
                    ],
                    cwd: None,
                    keep_open: true,
                    resume: false,
                    shell: None,
                    shell_none: true,
                    interactive: false,
                    env: Vec::new(),
                    label: None,
                    scrollback: Some(4096),
                    rows: None,
                    cols: None,
                    stream_output: true,
                },
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        let connection = RemoteConnection {
            client: Arc::clone(&client),
            session: created.session_id,
            pane: created.pane_ids[0].clone(),
        };
        tokio::time::sleep(Duration::from_millis(500)).await;

        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let flow = Arc::new(ShellFlow::new());
        let consumer_flow = Arc::clone(&flow);
        let seen = Arc::new(std::sync::Mutex::new((false, false)));
        let consumer_seen = Arc::clone(&seen);
        let consumer = tokio::spawn(async move {
            while let Some(action) = received.recv().await {
                match action {
                    Action::Terminal(shell::Msg::Output { bytes, .. }) => {
                        let mut seen = consumer_seen.lock().unwrap();
                        seen.1 |= String::from_utf8_lossy(&bytes).contains("REMOTE_RESYNC_DONE");
                        drop(seen);
                        consumer_flow.finish(bytes);
                    }
                    Action::Terminal(shell::Msg::Resync { bytes, .. }) => {
                        let mut seen = consumer_seen.lock().unwrap();
                        seen.1 |= String::from_utf8_lossy(&bytes).contains("REMOTE_RESYNC_DONE");
                    }
                    Action::Terminal(shell::Msg::Connection {
                        connection: shell::PaneConnection::Syncing,
                        ..
                    }) => {
                        consumer_seen.lock().unwrap().0 = true;
                    }
                    _ => {}
                }
            }
        });
        let outcome = watch_remote(
            shell::PaneId::from_number(1),
            &connection,
            outputs,
            actions,
            flow,
            Some(0),
            &mut None,
        )
        .await;
        assert!(matches!(outcome, WatchOutcome::Ended));
        consumer.await.unwrap();

        let (resyncing, final_output) = *seen.lock().unwrap();
        assert!(resyncing, "congested stream did not resynchronize");
        assert!(final_output, "stream catch-up missed final output");
    }
}

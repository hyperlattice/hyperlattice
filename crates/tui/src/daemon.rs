use crate::hosts;
use crate::paths::Paths;
use clap::{Args, Subcommand};
use eyre::{Context as _, Result, bail, eyre};
use hl_core::{
    NodeCapabilities, NodeId, NodeLoad, NodeName, NodeStatus, PlacementConstraints, PlacementScore,
    ProviderId, SessionId, placement_decision_with_tie_seed, placement_outcome_with_tie_seed,
};
use hl_engine::accounts::Profiles;
use hl_engine::live::LiveOptions;
use hl_engine::remote::{self, DaemonFile, DaemonPeer, EngineServerFrame, ListenOptions};
use hl_mux::client::MuxClient;
use hl_mux::server::{ListenOptions as MuxListenOptions, NodeOptions, ResizePolicy};
use hl_mux::wire::{Request, Response, ServerStatus};
use serde::Serialize;
use serde_json::json;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug, Default, Args)]
pub struct PlacementOptions {
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long)]
    pub os: Option<String>,
    #[arg(long)]
    pub arch: Option<String>,
    #[arg(long)]
    pub repository: Option<String>,
    #[arg(long)]
    pub provider: Option<String>,
    #[arg(
        long = "require",
        visible_alias = "constraint",
        value_delimiter = ',',
        help = "Placement constraint tag:x, repo:x, os:x, arch:x, account:x, provider:x, or quota:n; repeatable or comma-separated"
    )]
    pub requirements: Vec<String>,
}

impl PlacementOptions {
    fn constraints(&self) -> Result<PlacementConstraints> {
        let mut constraints = PlacementConstraints {
            tags: self.tags.clone(),
            os: self.os.clone(),
            arch: self.arch.clone(),
            repositories: self.repository.iter().cloned().collect(),
            provider: self.provider.clone(),
            account: None,
            min_quota_headroom_pct: None,
        };
        for requirement in &self.requirements {
            constraints
                .parse_requirement(requirement)
                .map_err(|error| eyre!("{error}"))?;
        }
        Ok(constraints)
    }

    pub fn is_default(&self) -> bool {
        self.tags.is_empty()
            && self.os.is_none()
            && self.arch.is_none()
            && self.repository.is_none()
            && self.provider.is_none()
            && self.requirements.is_empty()
    }
}

/// Adds placement requirements implied by an explicit account selector.
///
/// Provider selectors stay provider-wide; exact account selectors constrain both
/// the canonical account slug and its provider so a remote node cannot satisfy
/// one half of the pair with a different account.
pub fn infer_account_placement(
    data: PathBuf,
    adopt: bool,
    placement: &mut PlacementOptions,
    account: Option<&str>,
) -> Result<()> {
    let Some(selector) = account
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
    else {
        return Ok(());
    };
    let constraints = placement.constraints()?;
    let mut inferred_provider = None;
    let mut inferred_account = None;
    if let Some(provider) = ProviderId::parse(selector) {
        inferred_provider = Some(provider.slug().to_owned());
    } else {
        let profiles = Profiles::load(data, adopt);
        let wanted = selector.to_ascii_lowercase();
        let wanted_id = wanted.parse::<hl_core::AccountId>().ok();
        if let Some(record) = profiles.accounts().iter().find(|record| {
            wanted_id == Some(record.id)
                || record.slug.eq_ignore_ascii_case(&wanted)
                || format!("{} {}", record.provider.name(), record.label)
                    .eq_ignore_ascii_case(selector)
        }) {
            inferred_account = Some(record.slug.clone());
            inferred_provider = Some(record.provider.slug().to_owned());
        }
    }

    if let Some(provider) = inferred_provider {
        match constraints.provider.as_deref() {
            Some(existing) if existing.eq_ignore_ascii_case(&provider) => {}
            Some(existing) => bail!(
                "account {selector:?} requires provider {provider}, conflicting with placement provider {existing:?}"
            ),
            None => placement.requirements.push(format!("provider:{provider}")),
        }
    }
    if let Some(account) = inferred_account {
        match constraints.account.as_deref() {
            Some(existing) if existing.eq_ignore_ascii_case(&account) => {}
            Some(existing) => bail!(
                "account selector {selector:?} requires account {account}, conflicting with placement account {existing:?}"
            ),
            None => placement.requirements.push(format!("account:{account}")),
        }
    }
    Ok(())
}

pub struct PlacementChoice {
    pub node: NodeId,
    pub name: String,
    pub endpoint: String,
    pub score: PlacementScore,
    pub quota_account: Option<String>,
    pub local: bool,
}

#[derive(Debug, Subcommand)]
pub enum PeerCommand {
    #[command(about = "Register a federated remote daemon peer")]
    Add {
        name: String,
        endpoint: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        force: bool,
    },
    #[command(visible_alias = "list", about = "List federated remote daemon peers")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "List session summaries reported by federated peers")]
    Sessions {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove a federated remote daemon peer")]
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    #[command(about = "Run the distributed Hyperlattice daemon in the foreground")]
    Run {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(
            long,
            help = "Allow listening on a non-loopback address with a clear-text token"
        )]
        insecure_listen: bool,
        #[arg(long, default_value_t = remote::DEFAULT_REMOTE_ENGINE_PORT)]
        port: u16,
        #[arg(long)]
        node_name: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(
            long,
            help = "Override advertised scheduling concurrency slots (1-1024)"
        )]
        max_concurrency: Option<usize>,
        #[arg(long, help = "Mux endpoint proxied through this daemon's unified port")]
        mux_proxy: Option<String>,
        #[arg(long, hide = true)]
        adopt: bool,
    },
    #[command(about = "Start the distributed Hyperlattice daemon in the background")]
    Start {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(
            long,
            help = "Allow listening on a non-loopback address with a clear-text token"
        )]
        insecure_listen: bool,
        #[arg(long, default_value_t = remote::DEFAULT_REMOTE_ENGINE_PORT)]
        port: u16,
        #[arg(long)]
        node_name: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(
            long,
            help = "Override advertised scheduling concurrency slots (1-1024)"
        )]
        max_concurrency: Option<usize>,
        #[arg(long, help = "Mux endpoint proxied through this daemon's unified port")]
        mux_proxy: Option<String>,
    },
    #[command(about = "Check the distributed Hyperlattice daemon")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print the endpoint and token needed by remote clients")]
    ConnectInfo {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Connect to a local or remote daemon, starting it if needed")]
    Connect {
        #[arg(long, value_name = "HOST")]
        node: Option<String>,
        #[command(flatten)]
        placement: PlacementOptions,
        #[arg(
            long,
            help = "Open this remote session id or unique title after connecting"
        )]
        session: Option<String>,
    },
    #[command(about = "Hand off an idle local session to a federated daemon node")]
    Handoff {
        #[arg(help = "Session UUID or a unique session title")]
        session: String,
        node: String,
        #[arg(long, help = "Wait for the daemon to report the handoff result")]
        wait: bool,
    },
    #[command(about = "Choose the least-loaded daemon node matching placement constraints")]
    Place {
        #[command(flatten)]
        placement: PlacementOptions,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Discover running Hyperlattice daemons on SSH config and Tailscale hosts")]
    Discover {
        #[arg(long, help = "Register discovered daemons as federated peers")]
        add: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(subcommand, about = "Manage federated remote daemon peers")]
    Peer(PeerCommand),
    #[command(about = "Stop the distributed Hyperlattice daemon")]
    Stop,
    #[command(
        subcommand,
        about = "Run and manage the local mux node daemon (launchd on macOS)"
    )]
    Mux(MuxDaemonCommand),
}

fn daemon_root(paths: &Paths) -> PathBuf {
    paths.data.join("daemon")
}

fn live_options(paths: &Paths, adopt: bool) -> LiveOptions {
    LiveOptions {
        data: paths.data.clone(),
        adopt,
        workspace: None,
        scan_history: true,
        startup_usage: true,
        startup_spend: true,
    }
}

fn read_file(paths: &Paths) -> Result<DaemonFile> {
    remote::read_daemon_file(&daemon_root(paths))
        .ok_or_else(|| eyre::eyre!("Hyperlattice daemon is not running"))
}

pub fn token_for_endpoint(paths: &Paths, endpoint: &str) -> Option<String> {
    let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
    if let Some(token) = remote::read_daemon_file(&daemon_root(paths))
        .filter(|file| {
            file.endpoint
                .strip_prefix("tcp://")
                .unwrap_or(&file.endpoint)
                == address
        })
        .map(|file| file.token)
    {
        return Some(token);
    }
    load_peers(paths)
        .into_iter()
        .find(|peer| {
            peer.endpoint == endpoint
                || peer
                    .endpoint
                    .strip_prefix("tcp://")
                    .unwrap_or(&peer.endpoint)
                    == address
        })
        .map(|peer| peer.token)
}

async fn wait_for_daemon(paths: &Paths, pid: u32) -> Result<DaemonFile> {
    for _ in 0..50 {
        if let Some(file) = remote::read_daemon_file(&daemon_root(paths))
            && file.pid == pid
            && remote::probe_remote_capacity(&file.endpoint, &file.token)
                .await
                .is_ok()
        {
            return Ok(file);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!(
        "Hyperlattice daemon did not start; check {}",
        remote::daemon_log(&daemon_root(paths)).display()
    )
}

fn validate_max_concurrency(max_concurrency: Option<usize>) -> Result<()> {
    if let Some(max_concurrency) = max_concurrency
        && !(1..=1024).contains(&max_concurrency)
    {
        bail!("--max-concurrency must be between 1 and 1024");
    }
    Ok(())
}

fn require_loopback_or_insecure(host: IpAddr, insecure_listen: bool) -> Result<()> {
    if !host.is_loopback() && !insecure_listen {
        bail!(
            "{host} is not a loopback address and the daemon token is sent in clear text; \
             reach it over an ssh tunnel instead, or pass --insecure-listen to bind it anyway"
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn start_detached(
    paths: &Paths,
    host: IpAddr,
    insecure_listen: bool,
    port: u16,
    node_name: Option<&str>,
    tags: &[String],
    max_concurrency: Option<usize>,
    mux_proxy: Option<&str>,
    adopt: bool,
) -> Result<u32> {
    let root = daemon_root(paths);
    std::fs::create_dir_all(&root)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(remote::daemon_log(&root))?;
    let err = log.try_clone()?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg("--config-dir")
        .arg(&paths.config)
        .arg("--data-dir")
        .arg(&paths.data)
        .arg("daemon")
        .arg("run")
        .arg("--host")
        .arg(host.to_string())
        .arg("--port")
        .arg(port.to_string());
    if let Some(node_name) = node_name {
        command.arg("--node-name").arg(node_name);
    }
    for tag in tags {
        command.arg("--tag").arg(tag);
    }
    if let Some(max_concurrency) = max_concurrency {
        command
            .arg("--max-concurrency")
            .arg(max_concurrency.to_string());
    }
    if let Some(mux_proxy) = mux_proxy {
        command.arg("--mux-proxy").arg(mux_proxy);
    }
    if adopt {
        command.arg("--adopt");
    }
    if insecure_listen {
        command.arg("--insecure-listen");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(err));
    Ok(command.spawn()?.id())
}

pub fn remote_node_endpoint(paths: &Paths, node: &str) -> String {
    if node.starts_with("ssh://") {
        return node.to_owned();
    }
    if let Some(peer) = load_peers(paths).into_iter().find(|peer| peer.name == node) {
        return peer.endpoint;
    }
    let registered = hosts::load(paths)
        .ok()
        .and_then(|hosts| hosts.get(node).cloned());
    if let Some(host) = registered {
        if let Some(endpoint) = host.engine_endpoint {
            return endpoint;
        }
        let endpoint = host.endpoint;
        let Some(rest) = endpoint.strip_prefix("ssh://") else {
            return endpoint;
        };
        let target = rest.split_once('/').map_or(rest, |(target, _)| target);
        return format!("ssh://{target}");
    }
    format!("ssh://{node}")
}

pub async fn connect_endpoint(
    paths: &Paths,
    adopt: bool,
    node: Option<&str>,
    placement: &PlacementOptions,
) -> Result<String> {
    if let Some(node) = node {
        if node == "auto" {
            return Ok(choose_node_endpoint(paths, adopt, placement)
                .await?
                .endpoint);
        }
        if placement.is_default() {
            return Ok(remote_node_endpoint(paths, node));
        }
        bail!("placement constraints require --node auto");
    }
    if placement.is_default() {
        connect_or_start(paths, adopt).await
    } else {
        Ok(choose_node_endpoint(paths, adopt, placement)
            .await?
            .endpoint)
    }
}

fn local_placement_in_startup_grace(
    started: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    now < started + chrono::Duration::seconds(3)
}

fn local_placement_ready(
    constraints: &PlacementConstraints,
    capabilities: &NodeCapabilities,
    load: &NodeLoad,
) -> bool {
    constraints
        .provider
        .as_ref()
        .is_none_or(|provider| capabilities.providers.contains(provider))
        && constraints.repositories.iter().all(|repository| {
            capabilities
                .repositories
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(repository))
        })
        && constraints.account.as_ref().is_none_or(|account| {
            load.accounts
                .iter()
                .any(|entry| entry.slug.eq_ignore_ascii_case(account))
        })
        && constraints.min_quota_headroom_pct.is_none_or(|required| {
            load.accounts.iter().any(|entry| {
                constraints
                    .account
                    .as_ref()
                    .is_none_or(|account| entry.slug.eq_ignore_ascii_case(account))
                    && constraints
                        .provider
                        .as_ref()
                        .is_none_or(|provider| entry.provider.eq_ignore_ascii_case(provider))
                    && entry
                        .quota_headroom_pct
                        .is_some_and(|headroom| headroom >= required)
            }) || constraints.account.is_none()
                && constraints.provider.as_ref().is_some_and(|provider| {
                    load.provider_headroom
                        .get(provider)
                        .is_some_and(|headroom| *headroom >= required)
                })
        })
}

fn peer_placement_blocker(
    peer: &DaemonPeer,
    status: Option<&remote::DaemonPeerStatus>,
) -> Option<String> {
    let Some(status) = status else {
        return Some(format!("{} has no reported status", peer.name));
    };
    if !status.connected {
        let detail = status
            .error
            .as_deref()
            .map(|error| format!(" ({error})"))
            .unwrap_or_default();
        return Some(format!("{} is disconnected{detail}", peer.name));
    }
    if status.node.is_none() || status.capabilities.is_none() || status.load.is_none() {
        return Some(format!("{} has incomplete node status", peer.name));
    }
    None
}

const PLACEMENT_LEASE_TTL_SECONDS: i64 = 30;

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
struct PlacementLease {
    node: NodeId,
    expires_at: chrono::DateTime<chrono::Utc>,
}

fn placement_lease_root(root: &Path) -> PathBuf {
    root.join("placement-leases")
}

fn active_placement_leases(root: &Path) -> std::collections::HashMap<NodeId, usize> {
    let now = chrono::Utc::now();
    let mut active = std::collections::HashMap::new();
    let Ok(entries) = std::fs::read_dir(placement_lease_root(root)) else {
        return active;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let lease = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PlacementLease>(&bytes).ok());
        match lease {
            Some(lease) if lease.expires_at > now => {
                *active.entry(lease.node).or_insert(0) += 1;
            }
            Some(_) | None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    active
}

fn write_placement_lease(root: &Path, node: NodeId) -> Result<()> {
    let directory = placement_lease_root(root);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("could not create {}", directory.display()))?;
    let lease = PlacementLease {
        node,
        expires_at: chrono::Utc::now() + chrono::Duration::seconds(PLACEMENT_LEASE_TTL_SECONDS),
    };
    let id = uuid::Uuid::new_v4();
    let temporary = directory.join(format!(".{id}.tmp"));
    let path = directory.join(format!("{id}.json"));
    std::fs::write(&temporary, serde_json::to_vec(&lease)?)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    std::fs::rename(&temporary, &path)
        .with_context(|| format!("could not publish {}", path.display()))
}

async fn lock_placement_leases(root: &Path) -> Result<std::fs::File> {
    let directory = placement_lease_root(root);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("could not create {}", directory.display()))?;
    let path = directory.join("placement.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("could not open {}", path.display()))?;
    for attempt in 0..200 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if attempt < 199 => {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!("timed out waiting for {}", path.display());
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("could not lock {}", path.display()));
            }
        }
    }
    unreachable!("placement lease lock attempts always return")
}

fn apply_placement_leases(
    nodes: &mut [NodeStatus],
    leases: &std::collections::HashMap<NodeId, usize>,
) {
    for node in nodes {
        if let Some(pending) = leases.get(&node.node) {
            node.load.active_turns = node.load.active_turns.saturating_add(*pending);
        }
    }
}

fn apply_peer_probe(
    status: &mut remote::DaemonPeerStatus,
    probe: Result<remote::EngineServerFrame>,
) {
    status.checked = chrono::Utc::now();
    match probe {
        Ok(remote::EngineServerFrame::HelloOk {
            node,
            node_name,
            capabilities,
            load,
            sessions,
            ..
        }) => {
            status.node = Some(node);
            status.node_name = Some(node_name);
            status.capabilities = Some(capabilities);
            status.load = Some(load);
            status.sessions = sessions;
            status.connected = true;
            status.error = None;
        }
        Ok(_) => {
            status.connected = false;
            status.error = Some("unexpected remote engine peer response".into());
        }
        Err(error) => {
            status.connected = false;
            status.error = Some(error.to_string());
        }
    }
}

async fn refresh_connected_peer_statuses(
    peers: &[DaemonPeer],
    statuses: &mut [remote::DaemonPeerStatus],
) {
    use futures_util::StreamExt as _;

    // Disconnected peers are already retried by the daemon watcher; probing the
    // connected set keeps placement latency bounded while refreshing the load
    // values that determine the decision.
    let probes = futures_util::stream::iter(
        peers
            .iter()
            .filter(|peer| {
                statuses
                    .iter()
                    .any(|status| status.name == peer.name && status.connected)
            })
            .map(|peer| async move {
                (
                    peer.name.clone(),
                    remote::probe_remote_capacity(&peer.endpoint, &peer.token).await,
                )
            }),
    )
    .buffer_unordered(16)
    .collect::<Vec<_>>()
    .await;
    for (name, probe) in probes {
        if let Some(status) = statuses.iter_mut().find(|status| status.name == name) {
            apply_peer_probe(status, probe);
        }
    }
}

async fn wait_for_local_placement_hello(
    endpoint: &str,
    token: &str,
    constraints: &PlacementConstraints,
    started: chrono::DateTime<chrono::Utc>,
    mut hello: EngineServerFrame,
) -> Result<EngineServerFrame> {
    for _ in 0..30 {
        let ready = matches!(
            &hello,
            EngineServerFrame::HelloOk {
                capabilities,
                load,
                ..
            } if local_placement_ready(constraints, capabilities, load)
        );
        if ready || !local_placement_in_startup_grace(started, chrono::Utc::now()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        hello = remote::probe_remote_capacity(endpoint, token).await?;
    }
    Ok(hello)
}

async fn wait_for_peer_statuses(
    root: &Path,
    peers: &[DaemonPeer],
    mut statuses: Vec<remote::DaemonPeerStatus>,
) -> Vec<remote::DaemonPeerStatus> {
    if !peers.is_empty() {
        for _ in 0..30 {
            if peers
                .iter()
                .all(|peer| statuses.iter().any(|status| status.name == peer.name))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            statuses = remote::read_daemon_peer_status(root);
        }
    }
    statuses
}

pub async fn choose_node_endpoint(
    paths: &Paths,
    adopt: bool,
    placement: &PlacementOptions,
) -> Result<PlacementChoice> {
    choose_node_endpoint_inner(paths, adopt, placement, None, false).await
}

pub async fn choose_node_endpoint_for_workload(
    paths: &Paths,
    adopt: bool,
    placement: &PlacementOptions,
) -> Result<PlacementChoice> {
    let tie_seed = uuid::Uuid::new_v4().as_u128() as u64;
    choose_node_endpoint_inner(paths, adopt, placement, Some(tie_seed), true).await
}

async fn choose_node_endpoint_inner(
    paths: &Paths,
    adopt: bool,
    placement: &PlacementOptions,
    tie_seed: Option<u64>,
    reserve: bool,
) -> Result<PlacementChoice> {
    connect_or_start(paths, adopt).await?;
    let file = read_file(paths)?;
    let constraints = placement.constraints()?;
    let peers = load_peers(paths);
    let daemon_root = daemon_root(paths);
    let statuses = remote::read_daemon_peer_status(&daemon_root);
    let hello = remote::probe_remote_capacity(&file.endpoint, &file.token).await?;
    let local_wait = wait_for_local_placement_hello(
        &file.endpoint,
        &file.token,
        &constraints,
        file.started,
        hello,
    );
    let peer_wait = wait_for_peer_statuses(&daemon_root, &peers, statuses);
    let (hello, _) = tokio::join!(local_wait, peer_wait);
    let hello = hello?;
    let EngineServerFrame::HelloOk {
        node,
        node_name,
        capabilities,
        load,
        ..
    } = hello
    else {
        bail!("unexpected Hyperlattice daemon response");
    };
    let mut nodes = vec![NodeStatus {
        node,
        name: NodeName::new(node_name.clone()),
        capabilities,
        load,
        online: true,
    }];
    let mut endpoints = std::collections::HashMap::new();
    endpoints.insert(node, ("local".to_owned(), file.endpoint.clone(), true));

    let mut statuses = remote::read_daemon_peer_status(&daemon_root);
    refresh_connected_peer_statuses(&peers, &mut statuses).await;

    let mut unavailable_peers = Vec::new();
    for peer in peers {
        let status = statuses.iter().find(|status| status.name == peer.name);
        if let Some(reason) = peer_placement_blocker(&peer, status) {
            unavailable_peers.push(reason);
            continue;
        }
        let status = status.expect("available peers have statuses");
        let node = status.node.expect("available peers have node ids");
        let capabilities = status
            .capabilities
            .clone()
            .expect("available peers have capabilities");
        let load = status.load.clone().expect("available peers have load");
        let name = status
            .node_name
            .clone()
            .unwrap_or_else(|| peer.name.clone());
        nodes.push(NodeStatus {
            node,
            name: NodeName::new(name.clone()),
            capabilities,
            load,
            online: true,
        });
        endpoints.insert(node, (peer.name.clone(), peer.endpoint.clone(), false));
    }

    let _placement_lock = if reserve {
        match lock_placement_leases(&daemon_root).await {
            Ok(lock) => Some(lock),
            Err(error) => {
                eprintln!("could not serialize placement leases: {error}");
                None
            }
        }
    } else {
        None
    };
    if reserve {
        let leases = active_placement_leases(&daemon_root);
        apply_placement_leases(&mut nodes, &leases);
    }
    let decision = placement_decision_with_tie_seed(&nodes, &constraints, tie_seed)
        .map_err(|error| eyre::eyre!("invalid distributed node placement: {error}"))?;
    let Some(decision) = decision else {
        // Diagnostics are rare and operator-facing, so rebuild the detailed
        // outcome only after the fast successful-placement path misses.
        let outcome = placement_outcome_with_tie_seed(&nodes, &constraints, tie_seed)
            .map_err(|error| eyre::eyre!("invalid distributed node placement: {error}"))?;
        let reasons = outcome
            .rejections
            .iter()
            .take(3)
            .map(|rejection| format!("{}: {}", rejection.node_name, rejection.reasons.join(", ")))
            .collect::<Vec<_>>()
            .join("; ");
        let mut message = if reasons.is_empty() {
            "no online daemon node satisfies the placement constraints".to_owned()
        } else {
            format!(
                "no online daemon node satisfies the placement constraints ({reasons}{})",
                if outcome.rejections.len() > 3 {
                    "; …"
                } else {
                    ""
                }
            )
        };
        if !unavailable_peers.is_empty() {
            message.push_str("; unavailable peers: ");
            message.push_str(
                &unavailable_peers
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            if unavailable_peers.len() > 3 {
                message.push_str(", …");
            }
        }
        message.push_str(
            "; register a matching peer with `hyperlattice daemon discover --add` or relax the constraints",
        );
        bail!("{message}");
    };
    let selected = nodes
        .iter()
        .find(|node| node.node == decision.node)
        .ok_or_else(|| eyre::eyre!("selected daemon node is no longer available"))?;
    let score = decision.score;
    let quota_account = decision.quota_account;
    let (configured_name, endpoint, local) = endpoints
        .get(&selected.node)
        .cloned()
        .ok_or_else(|| eyre::eyre!("selected daemon node has no endpoint"))?;
    if reserve && let Err(error) = write_placement_lease(&daemon_root, selected.node) {
        eprintln!("could not record placement lease: {error}");
    }
    Ok(PlacementChoice {
        node: selected.node,
        name: if local {
            selected.name.to_string()
        } else {
            configured_name
        },
        endpoint,
        score,
        quota_account,
        local,
    })
}

pub async fn connect_or_start(paths: &Paths, adopt: bool) -> Result<String> {
    if let Ok(file) = read_file(paths) {
        match remote::probe_remote_capacity(&file.endpoint, &file.token).await {
            Ok(_) => return Ok(file.endpoint),
            Err(error) if error.to_string().contains("remote engine protocol") => {
                if file.protocol != remote::REMOTE_ENGINE_PROTOCOL {
                    bail!(
                        "the running Hyperlattice daemon uses remote engine protocol {}; stop it with `hyperlattice daemon stop` before connecting with this client",
                        file.protocol
                    );
                }
                return Err(error);
            }
            Err(_) => {}
        }
    }
    let pid = start_detached(
        paths,
        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        false,
        remote::DEFAULT_REMOTE_ENGINE_PORT,
        None,
        &[],
        None,
        None,
        adopt,
    )?;
    Ok(wait_for_daemon(paths, pid).await?.endpoint)
}

#[derive(Clone, Debug)]
struct DiscoveredPeer {
    name: String,
    endpoint: String,
    token: String,
    node: NodeId,
    node_name: String,
    sessions: usize,
    active_turns: usize,
    providers: Vec<String>,
}

fn ssh_config_hostnames(input: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in input.lines() {
        let line = line.split_once('#').map_or(line, |(line, _)| line).trim();
        let mut parts = line.split_whitespace();
        if !parts
            .next()
            .is_some_and(|keyword| keyword.eq_ignore_ascii_case("host"))
        {
            continue;
        }
        for pattern in parts {
            if pattern.contains('*')
                || pattern.contains('?')
                || pattern.starts_with('!')
                || !valid_peer_name(pattern)
            {
                continue;
            }
            hosts.push(pattern.to_owned());
        }
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

fn discovered_ssh_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    std::fs::read_to_string(PathBuf::from(home).join(".ssh/config"))
        .map(|config| ssh_config_hostnames(&config))
        .unwrap_or_default()
}

fn tailscale_dns_names(status: &str) -> Vec<String> {
    let Ok(status) = serde_json::from_str::<serde_json::Value>(status) else {
        return Vec::new();
    };
    let mut names: Vec<String> = status
        .get("Peer")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flat_map(|peers| peers.values())
        .filter(|peer| peer.get("Online").and_then(serde_json::Value::as_bool) != Some(false))
        .filter_map(|peer| {
            let host = peer.get("HostName").and_then(serde_json::Value::as_str);
            let dns = peer.get("DNSName").and_then(serde_json::Value::as_str);
            host.filter(|name| !name.is_empty()).or(dns)
        })
        .map(|name| name.trim_end_matches('.').to_owned())
        .filter(|name| valid_peer_name(name))
        .collect();
    names.sort();
    names.dedup();
    names
}

async fn discovered_tailscale_hosts() -> Vec<String> {
    let Ok(output) = tokio::process::Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .await
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8(output.stdout)
        .map(|status| tailscale_dns_names(&status))
        .unwrap_or_default()
}

async fn discovered_daemon_hosts() -> Vec<String> {
    let mut hosts = discovered_ssh_hosts();
    hosts.extend(discovered_tailscale_hosts().await);
    hosts.sort();
    hosts.dedup();
    hosts
}

fn discovered_ssh_endpoint(endpoint: &str, advertised: &str) -> String {
    let address = advertised.strip_prefix("tcp://").unwrap_or(advertised);
    let remote = address
        .parse::<std::net::SocketAddr>()
        .map(|mut socket| {
            if socket.ip().is_unspecified() {
                socket.set_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
            }
            socket.to_string()
        })
        .unwrap_or_else(|_| address.to_owned());
    let Some(rest) = endpoint.strip_prefix("ssh://") else {
        return endpoint.to_owned();
    };
    let target = rest.split_once('/').map_or(rest, |(target, _)| target);
    format!("ssh://{target}/{remote}")
}

async fn probe_ssh_daemon(name: String) -> Option<DiscoveredPeer> {
    let connect_endpoint = format!("ssh://{name}");
    let discovered = remote::discover_ssh_daemon(&connect_endpoint).await.ok()?;
    let endpoint = discovered_ssh_endpoint(&connect_endpoint, &discovered.endpoint);
    let token = discovered.token;
    let hello = remote::probe_remote_capacity(&endpoint, &token)
        .await
        .ok()?;
    let EngineServerFrame::HelloOk {
        node,
        node_name,
        capabilities,
        load,
        ..
    } = hello
    else {
        return None;
    };
    Some(DiscoveredPeer {
        name,
        endpoint,
        token,
        node,
        node_name,
        sessions: load.sessions,
        active_turns: load.active_turns,
        providers: capabilities.providers,
    })
}

async fn discover_ssh_daemons(paths: &Paths, add: bool, json_output: bool) -> Result<()> {
    use futures_util::StreamExt as _;

    let hosts = discovered_daemon_hosts().await;
    if hosts.is_empty() {
        println!("no SSH host aliases or online Tailscale peers found");
        return Ok(());
    }
    let mut discovered: Vec<_> =
        futures_util::stream::iter(hosts.into_iter().map(probe_ssh_daemon))
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .flatten()
            .collect();
    discovered.sort_by(|a, b| a.name.cmp(&b.name));
    let mut peers = load_peers(paths);
    let existing: std::collections::HashSet<_> =
        peers.iter().map(|peer| peer.name.clone()).collect();
    let mut added = 0_usize;
    if add {
        for peer in &discovered {
            if existing.contains(&peer.name) {
                continue;
            }
            peers.push(DaemonPeer {
                name: peer.name.clone(),
                endpoint: peer.endpoint.clone(),
                token: peer.token.clone(),
            });
            added += 1;
        }
        peers.sort_by(|a, b| a.name.cmp(&b.name));
        if added > 0 {
            save_peers(paths, &peers)?;
        }
    }
    if json_output {
        let output: Vec<_> = discovered
            .iter()
            .map(|peer| {
                json!({
                    "name": peer.name,
                    "endpoint": peer.endpoint,
                    "node": peer.node,
                    "node_name": peer.node_name,
                    "sessions": peer.sessions,
                    "active_turns": peer.active_turns,
                    "providers": peer.providers,
                    "registered": existing.contains(&peer.name) || add,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!("NAME	ENDPOINT	NODE	SESSIONS	ACTIVE	PROVIDERS");
        for peer in &discovered {
            println!(
                "{}	{}	{}	{}	{}	{}",
                peer.name,
                peer.endpoint,
                peer.node_name,
                peer.sessions,
                peer.active_turns,
                peer.providers.join(",")
            );
        }
        if discovered.is_empty() {
            println!("no running Hyperlattice daemons discovered");
        }
        if add {
            println!("added {added} daemon peers");
        }
    }
    Ok(())
}

fn valid_peer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn load_peers(paths: &Paths) -> Vec<DaemonPeer> {
    remote::read_daemon_peers(&daemon_root(paths))
}

pub fn peer_mux_endpoints(paths: &Paths, name: &str) -> Option<(String, Option<String>)> {
    let endpoint = load_peers(paths)
        .into_iter()
        .find(|peer| peer.name == name)?
        .endpoint;
    let rest = endpoint.strip_prefix("ssh://")?;
    let path = rest
        .split_once('/')
        .map(|(_, path)| path.trim_start_matches('/'));
    let has_explicit_remote = path.is_some_and(|path| !path.is_empty());
    let unified = if has_explicit_remote {
        endpoint.clone()
    } else {
        format!(
            "{}/{}",
            endpoint.trim_end_matches('/'),
            remote::default_ssh_remote()
        )
    };
    let target = rest.split_once('/').map_or(rest, |(target, _)| target);
    let fallback = if has_explicit_remote {
        format!("ssh://{target}")
    } else {
        endpoint
    };
    Some((unified, Some(fallback)))
}

fn save_peers(paths: &Paths, peers: &[DaemonPeer]) -> Result<()> {
    std::fs::create_dir_all(daemon_root(paths))?;
    remote::write_daemon_peers(&daemon_root(paths), peers)
}

async fn run_peer(paths: &Paths, command: PeerCommand) -> Result<()> {
    match command {
        PeerCommand::Add {
            name,
            endpoint,
            token,
            force,
        } => {
            if !valid_peer_name(&name) {
                bail!("peer names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            let endpoint = endpoint.unwrap_or_else(|| remote_node_endpoint(paths, &name));
            let mut endpoint = if endpoint.starts_with("ssh://") || endpoint.contains(':') {
                endpoint
            } else {
                remote_node_endpoint(paths, &endpoint)
            };
            let token = match token {
                Some(token) => token,
                None if endpoint.starts_with("ssh://") => {
                    if let Ok(discovered) = remote::discover_ssh_daemon(&endpoint).await {
                        let discovered_endpoint =
                            discovered_ssh_endpoint(&endpoint, &discovered.endpoint);
                        if remote::probe_remote_capacity(&discovered_endpoint, &discovered.token)
                            .await
                            .is_ok()
                        {
                            endpoint = discovered_endpoint;
                            discovered.token
                        } else {
                            remote::ensure_ssh_daemon(&endpoint).await?
                        }
                    } else {
                        remote::ensure_ssh_daemon(&endpoint).await?
                    }
                }
                None => bail!("TCP peers require --token"),
            };
            let mut peers = load_peers(paths);
            if peers.iter().any(|peer| peer.name == name) {
                if !force {
                    bail!("daemon peer already exists: {name}; use --force to replace it");
                }
                peers.retain(|peer| peer.name != name);
            }
            peers.push(DaemonPeer {
                name: name.clone(),
                endpoint,
                token,
            });
            peers.sort_by(|a, b| a.name.cmp(&b.name));
            save_peers(paths, &peers)?;
            println!("added daemon peer {name}");
        }
        PeerCommand::Ls { json } => {
            let peers = load_peers(paths);
            let statuses: std::collections::BTreeMap<_, _> =
                remote::read_daemon_peer_status(&daemon_root(paths))
                    .into_iter()
                    .map(|status| (status.name.clone(), status))
                    .collect();
            if json {
                let peers: Vec<_> = peers
                    .iter()
                    .map(|peer| {
                        let status = statuses.get(&peer.name);
                        json!({
                            "name": peer.name,
                            "endpoint": peer.endpoint,
                            "connected": status.is_some_and(|status| status.connected),
                            "node": status.and_then(|status| status.node),
                            "node_name": status.and_then(|status| status.node_name.as_deref()),
                            "checked": status.map(|status| status.checked),
                            "error": status.and_then(|status| status.error.as_deref()),
                            "capabilities": status.and_then(|status| status.capabilities.as_ref()),
                            "load": status.and_then(|status| status.load.as_ref()),
                            "sessions": status.map(|status| status.sessions.as_slice()).unwrap_or(&[]),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&peers)?);
            } else {
                println!("NAME\tENDPOINT\tSTATE\tNODE\tLOAD\tCAPABILITIES");
                for peer in peers {
                    let status = statuses.get(&peer.name);
                    let state = match status {
                        Some(status) if status.connected => "online",
                        Some(_) => "offline",
                        None => "unknown",
                    };
                    let node = status
                        .and_then(|status| status.node_name.as_deref())
                        .unwrap_or("-");
                    let load = status
                        .and_then(|status| status.load.as_ref())
                        .map(|load| {
                            let cpu = load
                                .cpu_load
                                .map(|cpu| format!(" {:.0}%", cpu * 100.0))
                                .unwrap_or_default();
                            let slots = status
                                .and_then(|status| status.capabilities.as_ref())
                                .map(|capabilities| format!("/{}", capabilities.max_concurrency))
                                .unwrap_or_default();
                            format!(
                                "{} chats {}{} active{}",
                                load.sessions, load.active_turns, slots, cpu
                            )
                        })
                        .unwrap_or_else(|| "-".into());
                    let capabilities = status
                        .and_then(|status| status.capabilities.as_ref())
                        .map(|capabilities| {
                            let mut parts =
                                vec![format!("{}/{}", capabilities.os, capabilities.arch)];
                            if !capabilities.tags.is_empty() {
                                parts.push(format!("tags:{}", capabilities.tags.join(",")));
                            }
                            if !capabilities.providers.is_empty() {
                                let providers = capabilities
                                    .providers
                                    .iter()
                                    .map(|provider| {
                                        status
                                            .and_then(|status| status.load.as_ref())
                                            .and_then(|load| load.provider_headroom.get(provider))
                                            .map(|headroom| format!("{provider}:{headroom:.0}%"))
                                            .unwrap_or_else(|| provider.clone())
                                    })
                                    .collect::<Vec<_>>()
                                    .join(",");
                                parts.push(format!("providers:{providers}"));
                            }
                            if !capabilities.repositories.is_empty() {
                                parts.push(format!("repos:{}", capabilities.repositories.len()));
                            }
                            parts.join(" ")
                        })
                        .unwrap_or_else(|| "-".into());
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        peer.name, peer.endpoint, state, node, load, capabilities
                    );
                }
            }
        }
        PeerCommand::Sessions { name, json } => {
            let peers = load_peers(paths);
            let selected: Vec<_> = if let Some(name) = &name {
                if !peers.iter().any(|peer| peer.name == *name) {
                    bail!("daemon peer not found: {name}");
                }
                peers.iter().filter(|peer| peer.name == *name).collect()
            } else {
                peers.iter().collect()
            };
            let statuses: std::collections::BTreeMap<_, _> =
                remote::read_daemon_peer_status(&daemon_root(paths))
                    .into_iter()
                    .map(|status| (status.name.clone(), status))
                    .collect();
            if json {
                let output: Vec<_> = selected
                    .iter()
                    .map(|peer| {
                        let status = statuses.get(&peer.name);
                        json!({
                            "name": peer.name,
                            "endpoint": peer.endpoint,
                            "connected": status.is_some_and(|status| status.connected),
                            "node": status.and_then(|status| status.node),
                            "node_name": status.and_then(|status| status.node_name.as_deref()),
                            "sessions": status.map(|status| status.sessions.as_slice()).unwrap_or(&[]),
                            "error": status.and_then(|status| status.error.as_deref()),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                println!("PEER\tSTATUS\tUPDATED\tPROJECT\tTITLE");
                for peer in selected {
                    let Some(status) = statuses.get(&peer.name) else {
                        continue;
                    };
                    for session in &status.sessions {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            peer.name,
                            format!("{:?}", session.status).to_lowercase(),
                            session.updated_at.format("%Y-%m-%d %H:%M"),
                            session.project_name,
                            session.title
                        );
                    }
                }
            }
        }
        PeerCommand::Remove { name } => {
            let mut peers = load_peers(paths);
            let before = peers.len();
            peers.retain(|peer| peer.name != name);
            if peers.len() == before {
                bail!("daemon peer not found: {name}");
            }
            save_peers(paths, &peers)?;
            println!("removed daemon peer {name}");
        }
    }
    Ok(())
}

async fn resolve_daemon_session(endpoint: &str, token: &str, selector: &str) -> Result<SessionId> {
    if let Ok(session) = selector.parse::<SessionId>() {
        return Ok(session);
    }
    let hello = remote::ping_remote(endpoint, token).await?;
    let EngineServerFrame::HelloOk { sessions, .. } = hello else {
        bail!("unexpected Hyperlattice daemon response");
    };
    if matches!(selector, "last" | "@last") {
        return sessions
            .first()
            .map(|session| session.session)
            .ok_or_else(|| eyre::eyre!("the daemon has no recent non-archived sessions"));
    }
    let exact: Vec<_> = sessions
        .iter()
        .filter(|session| session.title == selector)
        .collect();
    let insensitive: Vec<_> = sessions
        .iter()
        .filter(|session| session.title.eq_ignore_ascii_case(selector))
        .collect();
    let partial: Vec<_> = sessions
        .iter()
        .filter(|session| {
            session
                .title
                .to_ascii_lowercase()
                .contains(&selector.to_ascii_lowercase())
        })
        .collect();
    let matches = if !exact.is_empty() {
        exact
    } else if !insensitive.is_empty() {
        insensitive
    } else {
        partial
    };
    match matches.as_slice() {
        [session] => Ok(session.session),
        [] => bail!(
            "no recent daemon session matches {selector:?}; use `hyperlattice daemon status --json` or a session UUID"
        ),
        many => bail!(
            "session selector {selector:?} is ambiguous ({} matches); use a session UUID",
            many.len()
        ),
    }
}

pub async fn run(paths: &Paths, adopt: bool, command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Run {
            host,
            insecure_listen,
            port,
            node_name,
            tags,
            max_concurrency,
            mux_proxy,
            adopt: adopt_flag,
        } => {
            validate_max_concurrency(max_concurrency)?;
            require_loopback_or_insecure(host, insecure_listen)?;
            println!(
                "running Hyperlattice daemon on {} (data: {})",
                if port == 0 {
                    format!("{host}:0")
                } else {
                    format!("{host}:{port}")
                },
                paths.data.display()
            );
            remote::run_daemon(
                daemon_root(paths),
                ListenOptions { host, port },
                live_options(paths, adopt || adopt_flag),
                node_name,
                tags,
                max_concurrency,
                mux_proxy,
            )
            .await
        }
        DaemonCommand::Start {
            host,
            insecure_listen,
            port,
            node_name,
            tags,
            max_concurrency,
            mux_proxy,
        } => {
            validate_max_concurrency(max_concurrency)?;
            require_loopback_or_insecure(host, insecure_listen)?;
            if let Ok(file) = read_file(paths)
                && remote::probe_remote_capacity(&file.endpoint, &file.token)
                    .await
                    .is_ok()
            {
                println!(
                    "Hyperlattice daemon is already running on {}",
                    file.endpoint
                );
                return Ok(());
            }
            let pid = start_detached(
                paths,
                host,
                insecure_listen,
                port,
                node_name.as_deref(),
                &tags,
                max_concurrency,
                mux_proxy.as_deref(),
                adopt,
            )?;
            let file = wait_for_daemon(paths, pid).await?;
            println!(
                "started Hyperlattice daemon pid {} on {} (node {})",
                file.pid, file.endpoint, file.node_name
            );
            Ok(())
        }
        DaemonCommand::Status { json } => {
            let file = read_file(paths)?;
            let peer_status = remote::read_daemon_peer_status(&daemon_root(paths));
            let peers_online = peer_status.iter().filter(|peer| peer.connected).count();
            let peers_total = peer_status.len();
            match remote::ping_remote(&file.endpoint, &file.token).await {
                Ok(EngineServerFrame::HelloOk {
                    node,
                    node_name,
                    latest_seq,
                    protocol,
                    capabilities,
                    load,
                    sessions,
                    ..
                }) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "online": true,
                                "endpoint": file.endpoint,
                                "node": node,
                                "node_name": node_name,
                                "latest_seq": latest_seq,
                                "protocol": protocol,
                                "pid": file.pid,
                                "version": file.version,
                                "peers_online": peers_online,
                                "peers_total": peers_total,
                                "capabilities": capabilities,
                                "load": load,
                                "sessions": sessions,
                            }))?
                        );
                    } else {
                        let cpu = load
                            .cpu_load
                            .map(|cpu| format!("{:.0}% cpu", cpu * 100.0))
                            .unwrap_or_else(|| "cpu unknown".into());
                        println!(
                            "{}: online on {} ({} events, {} sessions, {} active of {} slots, {}, {}/{} peers online, pid {}, hyperlattice {})",
                            node_name,
                            file.endpoint,
                            latest_seq,
                            load.sessions,
                            load.active_turns,
                            capabilities.max_concurrency,
                            cpu,
                            peers_online,
                            peers_total,
                            file.pid,
                            file.version
                        );
                    }
                    Ok(())
                }
                Ok(_) => bail!("unexpected Hyperlattice daemon response"),
                Err(error) => bail!("Hyperlattice daemon is not reachable: {error}"),
            }
        }
        DaemonCommand::ConnectInfo { json } => {
            let file = read_file(paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&file)?);
            } else {
                println!("endpoint={}", file.endpoint);
                println!("token={}", file.token);
                println!("node={}", file.node);
                println!("node_name={}", file.node_name);
            }
            Ok(())
        }
        DaemonCommand::Handoff {
            session,
            node,
            wait,
        } => {
            let file = read_file(paths)?;
            let session = resolve_daemon_session(&file.endpoint, &file.token, &session).await?;
            let result = remote::send_remote_command_and_wait(
                &file.endpoint,
                &file.token,
                hl_core::EngineCommand::HandoffSession {
                    session,
                    node: node.clone(),
                },
                wait.then(|| session.to_string()).as_deref(),
                Duration::from_secs(600),
            )
            .await?;
            if wait && let remote::RemoteCommandResult::Notice { text, .. } = result {
                println!("{text}");
            } else {
                println!("handoff of {session} to {node} requested");
            }
            Ok(())
        }
        DaemonCommand::Place { placement, json } => {
            let choice = choose_node_endpoint(paths, adopt, &placement).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "node": choice.node,
                        "name": choice.name,
                        "endpoint": choice.endpoint,
                        "score": choice.score,
                        "quota_account": choice.quota_account,
                        "local": choice.local,
                    }))?
                );
            } else {
                println!(
                    "{}\t{}\t{}\tquota={}\tquota-account={}\tconcurrency={:.2}\tcpu={:.0}%\tmemory={:.0}%",
                    choice.name,
                    choice.endpoint,
                    if choice.local { "local" } else { "peer" },
                    choice
                        .score
                        .quota_headroom_pct
                        .map(|quota| format!("{quota:.0}%"))
                        .unwrap_or_else(|| "-".into()),
                    choice.quota_account.as_deref().unwrap_or("-"),
                    choice.score.concurrency_ratio,
                    choice.score.cpu_load * 100.0,
                    choice.score.memory_load * 100.0,
                );
            }
            Ok(())
        }
        DaemonCommand::Connect {
            node,
            placement,
            session: _,
        } => {
            let endpoint = connect_endpoint(paths, adopt, node.as_deref(), &placement).await?;
            println!("{endpoint}");
            Ok(())
        }
        DaemonCommand::Discover { add, json } => discover_ssh_daemons(paths, add, json).await,
        DaemonCommand::Peer(command) => run_peer(paths, command).await,
        DaemonCommand::Mux(command) => run_mux(paths, command).await,
        DaemonCommand::Stop => {
            let file = read_file(paths)?;
            remote::stop_remote_with_protocol(&file.endpoint, &file.token, file.protocol).await?;
            println!("stopped Hyperlattice daemon pid {}", file.pid);
            Ok(())
        }
    }
}

const LAUNCHD_LABEL: &str = "com.hyperlattice.daemon";

#[derive(Clone, Debug, Args)]
pub struct DaemonRunArgs {
    #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
    pub host: IpAddr,
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    #[arg(long, default_value_t = hl_mux::model::DEFAULT_SCROLLBACK)]
    pub scrollback: usize,
    #[arg(long, help = "Human-friendly name advertised by this node")]
    pub node_name: Option<String>,
    #[arg(long, help = "Capability tag advertised by this node; repeatable")]
    pub node_tag: Vec<String>,
    #[arg(
        long,
        help = "Bind this daemon to its Tailscale IPv4 address, defaulting to port 7411 and enabling whois auth"
    )]
    pub tailscale: bool,
    #[arg(
        long,
        help = "Allow Tailscale peers on this tailnet to authenticate with whois instead of a token"
    )]
    pub tailscale_auth: bool,
    #[arg(
        long,
        value_enum,
        default_value_t = ResizePolicy::ActiveClient,
        help = "How competing attached clients resize shared panes"
    )]
    pub resize_policy: ResizePolicy,
}

#[derive(Debug, Subcommand)]
pub enum MuxDaemonCommand {
    #[command(about = "Run the local Hyperlattice daemon in the foreground")]
    Run {
        #[command(flatten)]
        args: DaemonRunArgs,
    },
    #[command(about = "Install the local daemon as a macOS launchd agent")]
    Install {
        #[command(flatten)]
        args: DaemonRunArgs,
        #[arg(long, help = "Replace an existing launchd agent")]
        force: bool,
    },
    #[command(about = "Start the local daemon, installing the launchd agent when needed")]
    Start {
        #[command(flatten)]
        args: DaemonRunArgs,
    },
    #[command(about = "Stop the local daemon")]
    Stop,
    #[command(about = "Restart the local daemon")]
    Restart {
        #[command(flatten)]
        args: DaemonRunArgs,
    },
    #[command(about = "Show local daemon and node status")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Rotate large daemon logs and keep one previous generation")]
    RotateLogs,
    #[command(about = "Print recent daemon log output")]
    Logs {
        #[arg(long, default_value_t = 80, help = "Number of recent lines to print")]
        lines: usize,
        #[arg(long, help = "Read the launchd stderr log instead of stdout")]
        error: bool,
    },
    #[command(about = "Diagnose daemon identity, permissions, and launchd state")]
    Doctor {
        #[arg(long)]
        json: bool,
        #[arg(
            long,
            help = "Repair unsafe permissions and stale server state when possible"
        )]
        fix: bool,
    },
    #[command(about = "Remove the macOS launchd agent")]
    Uninstall,
}

fn node_options(args: &DaemonRunArgs) -> NodeOptions {
    NodeOptions {
        name: args.node_name.clone(),
        tags: args.node_tag.clone(),
    }
}

fn tailscale_ipv4() -> Result<IpAddr> {
    let binary = crate::hosts::tailscale_binary();
    let output = std::process::Command::new(&binary)
        .args(["ip", "-4"])
        .output()
        .map_err(|error| {
            eyre!(
                "could not run `{} ip -4`: {error}. Install Tailscale or put tailscale in PATH",
                binary.display()
            )
        })?;
    if !output.status.success() {
        bail!(
            "tailscale ip -4 failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_tailscale_ipv4(&String::from_utf8_lossy(&output.stdout))
}

fn parse_tailscale_ipv4(stdout: &str) -> Result<IpAddr> {
    let address = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| eyre!("tailscale did not report an IPv4 address"))?;
    Ok(IpAddr::V4(address.parse().map_err(|_| {
        eyre!("tailscale reported invalid IPv4 address `{address}`")
    })?))
}

fn listen_options(args: &DaemonRunArgs) -> Result<MuxListenOptions> {
    let mut options = MuxListenOptions {
        host: args.host,
        port: args.port,
        tailscale_auth: args.tailscale_auth,
        resize_policy: args.resize_policy,
    };
    if args.tailscale {
        options.host = tailscale_ipv4()?;
        if options.port == 0 {
            options.port = 7411;
        }
        options.tailscale_auth = true;
    }
    Ok(options)
}

fn xml_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn launchd_plist(
    label: &str,
    program_arguments: &[PathBuf],
    stdout: &Path,
    stderr: &Path,
) -> String {
    let arguments = program_arguments
        .iter()
        .map(|arg| {
            format!(
                "        <string>{}</string>\n",
                xml_escape(&arg.to_string_lossy())
            )
        })
        .collect::<String>();
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "    <key>Label</key>\n",
            "    <string>{}</string>\n",
            "    <key>ProgramArguments</key>\n",
            "    <array>\n",
            "{}",
            "    </array>\n",
            "    <key>RunAtLoad</key>\n",
            "    <true/>\n",
            "    <key>KeepAlive</key>\n",
            "    <true/>\n",
            "    <key>StandardOutPath</key>\n",
            "    <string>{}</string>\n",
            "    <key>StandardErrorPath</key>\n",
            "    <string>{}</string>\n",
            "    <key>ProcessType</key>\n",
            "    <string>Background</string>\n",
            "</dict>\n",
            "</plist>\n"
        ),
        xml_escape(label),
        arguments,
        xml_escape(&stdout.to_string_lossy()),
        xml_escape(&stderr.to_string_lossy()),
    )
}

const MAX_DAEMON_LOG_BYTES: u64 = 1024 * 1024;

fn rotate_log_if_needed(path: &Path) -> Result<bool> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Ok(false);
    };
    if metadata.len() <= MAX_DAEMON_LOG_BYTES {
        return Ok(false);
    }
    let rotated = path.with_file_name(format!(
        "{}.1",
        path.file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
    ));
    if rotated.exists() {
        std::fs::remove_file(&rotated)?;
    }
    std::fs::rename(path, rotated)?;
    Ok(true)
}

fn rotate_daemon_logs(paths: &Paths) -> Result<usize> {
    let mut rotated = 0;
    for name in ["daemon.log", "daemon.error.log"] {
        if rotate_log_if_needed(&paths.data.join(name))? {
            rotated += 1;
        }
    }
    Ok(rotated)
}

fn daemon_arguments(paths: &Paths, args: &DaemonRunArgs) -> Result<Vec<PathBuf>> {
    let executable = std::env::current_exe().context("could not resolve the current executable")?;
    let mut arguments = vec![
        executable,
        PathBuf::from("--config-dir"),
        paths.config.clone(),
        PathBuf::from("--data-dir"),
        paths.data.clone(),
        PathBuf::from("daemon"),
        PathBuf::from("run"),
        PathBuf::from("--host"),
        PathBuf::from(args.host.to_string()),
        PathBuf::from("--port"),
        PathBuf::from(args.port.to_string()),
        PathBuf::from("--scrollback"),
        PathBuf::from(args.scrollback.to_string()),
    ];
    if args.tailscale {
        arguments.push(PathBuf::from("--tailscale"));
    }
    if args.tailscale_auth {
        arguments.push(PathBuf::from("--tailscale-auth"));
    }
    arguments.push(PathBuf::from("--resize-policy"));
    arguments.push(PathBuf::from(args.resize_policy.as_str()));
    if let Some(name) = &args.node_name {
        arguments.push(PathBuf::from("--node-name"));
        arguments.push(PathBuf::from(name));
    }
    for tag in &args.node_tag {
        arguments.push(PathBuf::from("--node-tag"));
        arguments.push(PathBuf::from(tag));
    }
    Ok(arguments)
}

fn launchd_agent_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| eyre!("could not resolve the home directory"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn write_owner_only(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("plist.tmp");
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn desired_launchd_plist(paths: &Paths, args: &DaemonRunArgs) -> Result<String> {
    let stdout = paths.data.join("daemon.log");
    let stderr = paths.data.join("daemon.error.log");
    Ok(launchd_plist(
        LAUNCHD_LABEL,
        &daemon_arguments(paths, args)?,
        &stdout,
        &stderr,
    ))
}

#[cfg(target_os = "macos")]
fn launchd_plist_current(paths: &Paths, args: &DaemonRunArgs) -> Result<bool> {
    let plist = launchd_agent_path()?;
    let Ok(existing) = std::fs::read_to_string(&plist) else {
        return Ok(false);
    };
    Ok(existing == desired_launchd_plist(paths, args)?)
}

fn install_launchd(paths: &Paths, args: &DaemonRunArgs, force: bool) -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        bail!(
            "daemon install currently supports macOS launchd; use `hyperlattice daemon start` on this platform"
        );
    }
    if args.tailscale {
        let _ = tailscale_ipv4()?;
    }
    let plist = launchd_agent_path()?;
    if plist.exists() && !force {
        bail!(
            "launchd agent already exists at {}; pass --force to replace it",
            plist.display()
        );
    }
    write_owner_only(&plist, &desired_launchd_plist(paths, args)?)?;
    println!("installed {}", plist.display());
    Ok(plist)
}

#[cfg(target_os = "macos")]
fn user_id() -> Result<String> {
    let output = std::process::Command::new("id")
        .arg("-u")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("could not resolve the current user id");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn launchctl(arguments: &[&str]) -> Result<std::process::Output> {
    Ok(std::process::Command::new("launchctl")
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .output()?)
}

#[cfg(target_os = "macos")]
fn launchd_service_target() -> Result<String> {
    Ok(format!("gui/{}/{}", user_id()?, LAUNCHD_LABEL))
}

#[cfg(target_os = "macos")]
fn start_launchd(paths: &Paths, args: &DaemonRunArgs) -> Result<()> {
    let plist = launchd_agent_path()?;
    if !plist.exists() {
        install_launchd(paths, args, false)?;
    } else if !launchd_plist_current(paths, args)? {
        let _ = stop_launchd()?;
        install_launchd(paths, args, true)?;
        println!("updated {}", plist.display());
    }
    let domain = format!("gui/{}", user_id()?);
    let service = launchd_service_target()?;
    let plist_text = plist.to_string_lossy().into_owned();
    let bootstrap = launchctl(&["bootstrap", &domain, &plist_text])?;
    if !bootstrap.status.success() {
        let bootstrap_error = String::from_utf8_lossy(&bootstrap.stderr).trim().to_owned();
        let kickstart = launchctl(&["kickstart", "-k", &service])?;
        if !kickstart.status.success() {
            let kickstart_error = String::from_utf8_lossy(&kickstart.stderr).trim().to_owned();
            bail!("could not start the launchd daemon: {bootstrap_error}; {kickstart_error}");
        }
    }
    println!("started {LAUNCHD_LABEL}");
    Ok(())
}

#[cfg(target_os = "macos")]
fn stop_launchd() -> Result<bool> {
    let service = launchd_service_target()?;
    let output = launchctl(&["bootout", &service])?;
    if output.status.success() {
        println!("stopped {LAUNCHD_LABEL}");
        return Ok(true);
    }
    let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if error.contains("No such process") || error.contains("Could not find") {
        return Ok(false);
    }
    bail!("could not stop the launchd daemon: {error}")
}

#[cfg(target_os = "macos")]
fn launchd_loaded() -> bool {
    launchd_service_target().is_ok_and(|service| {
        launchctl(&["print", &service]).is_ok_and(|output| output.status.success())
    })
}

#[derive(Clone, Debug, Serialize)]
struct DaemonStatusReport {
    platform: String,
    launchd_agent: Option<String>,
    launchd_loaded: bool,
    server: Option<ServerStatus>,
    error: Option<String>,
}

async fn status(paths: &Paths, json: bool) -> Result<()> {
    let launchd_agent = if cfg!(target_os = "macos") {
        launchd_agent_path()
            .ok()
            .filter(|path| path.exists())
            .map(|path| path.display().to_string())
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let launchd_loaded = launchd_loaded();
    #[cfg(not(target_os = "macos"))]
    let launchd_loaded = false;
    let root = paths.data.join("mux");
    let server = match MuxClient::connect_root(&root, false).await {
        Ok(client) => match client.request(Request::ServerStatus).await {
            Ok(Response::ServerStatus(status)) => Some(status),
            Ok(_) => None,
            Err(_) => None,
        },
        Err(_) => None,
    };
    let report = DaemonStatusReport {
        platform: format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
        launchd_agent,
        launchd_loaded,
        error: None,
        server,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("platform: {}", report.platform);
    if let Some(agent) = &report.launchd_agent {
        println!("launchd agent: {agent}");
    } else if cfg!(target_os = "macos") {
        println!("launchd agent: not installed");
    }
    if cfg!(target_os = "macos") {
        println!(
            "launchd: {}",
            if report.launchd_loaded {
                "running"
            } else {
                "not running"
            }
        );
    }
    if let Some(server) = &report.server {
        println!("server: online");
        println!("endpoint: {}", server.endpoint);
        println!("pid: {}", server.pid);
        if let Some(node) = &server.node {
            println!("node: {} ({})", node.name, node.id.short());
            println!("platform: {} {}", node.os, node.arch);
            if !node.tags.is_empty() {
                println!("tags: {}", node.tags.join(","));
            }
        }
        println!("sessions: {}", server.sessions);
        println!("panes: {}", server.panes);
        if let Some(bytes) = server.memory_bytes {
            println!("memory: {:.1} MiB", bytes as f64 / 1024.0 / 1024.0);
        }
    } else {
        println!("server: offline");
    }
    Ok(())
}

fn tail_text(path: &Path, lines: usize) -> Result<String> {
    const MAX_TAIL_READ: u64 = 256 * 1024;
    let mut file =
        std::fs::File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(MAX_TAIL_READ);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut rows: Vec<&str> = text.lines().collect();
    if start != 0 && !rows.is_empty() {
        rows.remove(0);
    }
    let rows = rows
        .into_iter()
        .rev()
        .take(lines.clamp(1, 10_000))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>();
    Ok(rows.join("\n"))
}

fn logs(paths: &Paths, lines: usize, error: bool) -> Result<()> {
    let name = if error {
        "daemon.error.log"
    } else {
        "daemon.log"
    };
    let path = paths.data.join(name);
    if !path.exists() {
        bail!(
            "{} does not exist; launchd writes it after `hyperlattice daemon start`",
            path.display()
        );
    }
    println!("==> {} <==", path.display());
    let text = tail_text(&path, lines)?;
    if !text.is_empty() {
        println!("{text}");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
struct DoctorCheck {
    name: String,
    status: String,
    detail: String,
}

impl DoctorCheck {
    fn new(name: impl Into<String>, status: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: status.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct DoctorReport {
    ok: bool,
    warnings: usize,
    failures: usize,
    checks: Vec<DoctorCheck>,
}

fn private_file_check(path: &Path, fix: bool) -> DoctorCheck {
    #[cfg(not(unix))]
    let _ = fix;
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "state file".into());
    if !path.exists() {
        return DoctorCheck::new(
            format!("{file} permissions"),
            "warn",
            format!("{} does not exist", path.display()),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = path
            .metadata()
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0o777);
        if mode & 0o077 == 0 {
            return DoctorCheck::new(
                format!("{file} permissions"),
                "pass",
                format!("{} is owner-only", path.display()),
            );
        }
        if fix && std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_ok() {
            return DoctorCheck::new(
                format!("{file} permissions"),
                "pass",
                format!("{} was repaired to owner-only", path.display()),
            );
        }
        DoctorCheck::new(
            format!("{file} permissions"),
            "fail",
            format!(
                "{} is mode {:o}; expected owner-only{}",
                path.display(),
                mode & 0o777,
                if fix {
                    " (automatic repair failed)"
                } else {
                    "; run `hyperlattice daemon doctor --fix`"
                }
            ),
        )
    }
    #[cfg(not(unix))]
    DoctorCheck::new(
        format!("{file} permissions"),
        "warn",
        "permission inspection is unavailable on this platform",
    )
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success() && !output.stdout.is_empty())
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    true
}

fn endpoint_ip(endpoint: &str) -> Option<IpAddr> {
    let authority = endpoint.strip_prefix("tcp://")?;
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next()?
    } else {
        authority.rsplit_once(':')?.0
    };
    host.parse().ok()
}

fn tailscale_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let octets = address.octets();
            octets[0] == 100 && (64..128).contains(&octets[1])
        }
        IpAddr::V6(address) => {
            let segments = address.segments();
            segments[..3] == [0xfd7a, 0x115c, 0xa1e0]
        }
    }
}

fn endpoint_check(endpoint: &str, tailscale_auth: bool) -> DoctorCheck {
    let loopback = endpoint.starts_with("tcp://127.")
        || endpoint.starts_with("tcp://localhost")
        || endpoint.starts_with("tcp://[::1]");
    if loopback {
        DoctorCheck::new(
            "network exposure",
            "pass",
            format!("{endpoint} is loopback-only"),
        )
    } else if tailscale_auth && endpoint_ip(endpoint).is_some_and(tailscale_address) {
        DoctorCheck::new(
            "network exposure",
            "pass",
            format!("{endpoint} is a Tailscale address using whois authentication"),
        )
    } else {
        DoctorCheck::new(
            "network exposure",
            "warn",
            format!(
                "{endpoint} may be reachable remotely; mux TCP is authenticated but not encrypted"
            ),
        )
    }
}

async fn query_server_status(paths: &Paths) -> Option<ServerStatus> {
    let client = MuxClient::connect_root(&paths.data.join("mux"), false)
        .await
        .ok()?;
    match client.request(Request::ServerStatus).await.ok()? {
        Response::ServerStatus(status) => Some(status),
        _ => None,
    }
}

async fn doctor(paths: &Paths, json: bool, fix: bool) -> Result<()> {
    let root = paths.data.join("mux");
    let mut checks = vec![DoctorCheck::new(
        "platform",
        "pass",
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
    )];

    let node_path = hl_mux::server::node_file(&root);
    if node_path.exists()
        && std::fs::read(&node_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<hl_mux::model::NodeInfo>(&bytes).ok())
            .is_some()
    {
        checks.push(DoctorCheck::new(
            "node identity",
            "pass",
            format!("{} is present and valid", node_path.display()),
        ));
    } else {
        checks.push(DoctorCheck::new(
            "node identity",
            "fail",
            format!("{} is missing or invalid", node_path.display()),
        ));
    }
    checks.push(private_file_check(&root.join("node.json"), fix));
    checks.push(private_file_check(&root.join("server.json"), fix));
    checks.push(private_file_check(&paths.config.join("hosts.json"), fix));
    checks.push(private_file_check(&paths.data.join("node-cache.json"), fix));
    let host_session_cache = paths.data.join("host-session-cache.json");
    if host_session_cache.exists() {
        checks.push(private_file_check(&host_session_cache, fix));
    }
    let control_socket = root.join("control.sock");
    if control_socket.exists() {
        checks.push(private_file_check(&control_socket, fix));
    }

    if let Some(server) = query_server_status(paths).await {
        checks.push(DoctorCheck::new(
            "server",
            "pass",
            format!("online at {} with pid {}", server.endpoint, server.pid),
        ));
        checks.push(endpoint_check(
            &server.endpoint,
            server
                .capabilities
                .iter()
                .any(|capability| capability == "tailscale_auth"),
        ));
        if let Some(node) = &server.node {
            checks.push(DoctorCheck::new(
                "node advertisement",
                "pass",
                format!(
                    "{} ({}) on {} {}",
                    node.name,
                    node.id.short(),
                    node.os,
                    node.arch
                ),
            ));
        } else {
            checks.push(DoctorCheck::new(
                "node advertisement",
                "fail",
                "server status did not include node identity",
            ));
        }
        if server.memory_bytes.is_some() {
            checks.push(DoctorCheck::new(
                "memory reporting",
                "pass",
                "server reports resident memory",
            ));
        } else {
            checks.push(DoctorCheck::new(
                "memory reporting",
                "warn",
                "server does not report resident memory on this platform",
            ));
        }
    } else {
        if let Some(file) = hl_mux::server::read_server_file(&root) {
            if pid_alive(file.pid) {
                checks.push(DoctorCheck::new(
                    "stale server state",
                    "warn",
                    format!(
                        "server pid {} exists but did not answer; check `daemon logs --error`",
                        file.pid
                    ),
                ));
            } else if fix && std::fs::remove_file(hl_mux::server::server_file(&root)).is_ok() {
                checks.push(DoctorCheck::new(
                    "stale server state",
                    "pass",
                    format!(
                        "removed server.json for dead pid {}; run `daemon start` to recreate it",
                        file.pid
                    ),
                ));
            } else {
                checks.push(DoctorCheck::new(
                    "stale server state",
                    "fail",
                    format!(
                        "server.json points at dead pid {}; run `daemon doctor --fix`",
                        file.pid
                    ),
                ));
            }
        }
        checks.push(DoctorCheck::new(
            "server",
            "fail",
            "mux server is offline or did not answer ServerStatus",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        let installed = launchd_agent_path().ok().is_some_and(|path| path.exists());
        let loaded = launchd_loaded();
        match (installed, loaded) {
            (true, true) => checks.push(DoctorCheck::new(
                "launchd",
                "pass",
                format!("{LAUNCHD_LABEL} is installed and running"),
            )),
            (false, false) => checks.push(DoctorCheck::new(
                "launchd",
                "warn",
                "launchd agent is not installed; foreground/manual daemon mode is active or the daemon is stopped",
            )),
            (true, false) => checks.push(DoctorCheck::new(
                "launchd",
                "warn",
                "launchd agent is installed but not currently loaded",
            )),
            (false, true) => checks.push(DoctorCheck::new(
                "launchd",
                "warn",
                "launchd service is loaded but its plist file is missing",
            )),
        }
    }

    let failures = checks.iter().filter(|check| check.status == "fail").count();
    let warnings = checks.iter().filter(|check| check.status == "warn").count();
    let report = DoctorReport {
        ok: failures == 0,
        warnings,
        failures,
        checks,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for check in &report.checks {
            println!("[{}] {}: {}", check.status, check.name, check.detail);
        }
        println!(
            "doctor: {} failure(s), {} warning(s)",
            report.failures, report.warnings
        );
    }
    if !report.ok {
        bail!("daemon doctor found {} failure(s)", report.failures);
    }
    Ok(())
}

async fn probe_server(root: &std::path::Path) -> Option<ServerStatus> {
    let client = MuxClient::connect_root(root, false).await.ok()?;
    match client.request(Request::ServerStatus).await {
        Ok(Response::ServerStatus(status)) => Some(status),
        _ => None,
    }
}

async fn wait_for_server(root: &std::path::Path) -> Result<ServerStatus> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(status) = probe_server(root).await {
            return Ok(status);
        }
        if std::time::Instant::now() >= deadline {
            bail!("daemon started but did not answer within 5 seconds");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn start(paths: &Paths, args: &DaemonRunArgs) -> Result<()> {
    let rotated = rotate_daemon_logs(paths)?;
    if rotated > 0 {
        println!("rotated {rotated} daemon log(s)");
    }
    #[cfg(target_os = "macos")]
    {
        let running = probe_server(&paths.data.join("mux")).await.is_some();
        if !running || !launchd_plist_current(paths, args)? {
            start_launchd(paths, args)?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        hl_mux::server::start_detached_with_node(
            &paths.data.join("mux"),
            listen_options(args)?,
            node_options(args),
        )
        .await?;
    }
    let status = wait_for_server(&paths.data.join("mux")).await?;
    if let Some(node) = status.node {
        println!(
            "node `{}` ({}) online at {}",
            node.name,
            node.id.short(),
            status.endpoint
        );
    } else {
        println!("daemon online at {}", status.endpoint);
    }
    if args.tailscale_auth {
        println!(
            "register this node from another tailnet machine with `hyperlattice hosts discover --add`"
        );
    }
    Ok(())
}

async fn stop_server(paths: &Paths) -> Result<bool> {
    let Ok(client) = MuxClient::connect_root(&paths.data.join("mux"), false).await else {
        return Ok(false);
    };
    let _ = client.request(Request::ServerStop).await?;
    println!("stopped the local daemon");
    Ok(true)
}

async fn stop(paths: &Paths) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let launchd = stop_launchd()?;
        let server = stop_server(paths).await?;
        if !launchd && !server {
            println!("daemon is not running");
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if stop_server(paths).await? {
            Ok(())
        } else {
            println!("daemon is not running");
            Ok(())
        }
    }
}

pub async fn run_mux(paths: &Paths, command: MuxDaemonCommand) -> Result<()> {
    match command {
        MuxDaemonCommand::Run { args } => {
            hl_mux::server::run_server_with_node(
                paths.data.join("mux"),
                args.scrollback,
                listen_options(&args)?,
                node_options(&args),
            )
            .await
        }
        MuxDaemonCommand::Install { args, force } => {
            install_launchd(paths, &args, force)?;
            Ok(())
        }
        MuxDaemonCommand::Start { args } => start(paths, &args).await,
        MuxDaemonCommand::Stop => stop(paths).await,
        MuxDaemonCommand::Restart { args } => {
            stop(paths).await?;
            start(paths, &args).await
        }
        MuxDaemonCommand::Status { json } => status(paths, json).await,
        MuxDaemonCommand::RotateLogs => {
            let rotated = rotate_daemon_logs(paths)?;
            if rotated == 0 {
                println!("daemon logs are below the rotation threshold");
            } else {
                println!("rotated {rotated} daemon log(s)");
            }
            Ok(())
        }
        MuxDaemonCommand::Logs { lines, error } => logs(paths, lines, error),
        MuxDaemonCommand::Doctor { json, fix } => doctor(paths, json, fix).await,
        MuxDaemonCommand::Uninstall => {
            #[cfg(target_os = "macos")]
            {
                let _ = stop_launchd();
                let plist = launchd_agent_path()?;
                if plist.exists() {
                    std::fs::remove_file(&plist)?;
                    println!("removed {}", plist.display());
                } else {
                    println!("launchd agent is not installed");
                }
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            {
                bail!("daemon uninstall currently supports macOS launchd")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_placement_startup_grace_only_applies_to_new_daemons() {
        let started = chrono::Utc::now();
        assert!(local_placement_in_startup_grace(
            started,
            started + chrono::Duration::milliseconds(2999)
        ));
        assert!(!local_placement_in_startup_grace(
            started,
            started + chrono::Duration::seconds(3)
        ));
    }

    #[tokio::test]
    async fn long_running_local_daemon_does_not_reprobe_before_peer_placement() {
        let constraints = PlacementConstraints {
            provider: Some("missing".into()),
            ..PlacementConstraints::default()
        };
        let hello = remote::EngineServerFrame::HelloOk {
            protocol: remote::REMOTE_ENGINE_PROTOCOL,
            node: NodeId::from_u128(60),
            node_name: "local".into(),
            latest_seq: 0,
            capabilities: NodeCapabilities::default(),
            load: NodeLoad::default(),
            sessions: Vec::new(),
            snapshot: None,
            epoch: None,
            session_summary_version: 0,
        };
        let hello = wait_for_local_placement_hello(
            "tcp://127.0.0.1:1",
            "token",
            &constraints,
            chrono::Utc::now() - chrono::Duration::seconds(10),
            hello,
        )
        .await
        .unwrap();
        assert!(matches!(hello, remote::EngineServerFrame::HelloOk { .. }));
    }

    #[test]
    fn provider_only_readiness_does_not_require_known_quota_headroom() {
        let capabilities = NodeCapabilities {
            providers: vec!["codex".into()],
            ..NodeCapabilities::default()
        };
        let load = NodeLoad {
            accounts: vec![hl_core::NodeAccountStatus {
                slug: "main".into(),
                provider: "codex".into(),
                quota_headroom_pct: None,
            }],
            ..NodeLoad::default()
        };
        let constraints = PlacementConstraints {
            provider: Some("codex".into()),
            ..PlacementConstraints::default()
        };
        assert!(local_placement_ready(&constraints, &capabilities, &load));

        let quota_constraints = PlacementConstraints {
            provider: Some("codex".into()),
            min_quota_headroom_pct: Some(1.0),
            ..PlacementConstraints::default()
        };
        assert!(!local_placement_ready(
            &quota_constraints,
            &capabilities,
            &load
        ));
    }

    #[test]
    fn placement_leases_count_active_nodes_and_expire() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let directory = placement_lease_root(root);
        std::fs::create_dir_all(&directory).unwrap();
        let active_node = NodeId::from_u128(50);
        let expired_node = NodeId::from_u128(51);
        write_placement_lease(root, active_node).unwrap();
        std::fs::write(
            directory.join("expired.json"),
            serde_json::to_vec(&PlacementLease {
                node: expired_node,
                expires_at: chrono::Utc::now() - chrono::Duration::seconds(1),
            })
            .unwrap(),
        )
        .unwrap();
        std::fs::write(directory.join("corrupt.json"), b"not json").unwrap();

        let active = active_placement_leases(root);
        assert_eq!(active.get(&active_node), Some(&1));
        assert!(!active.contains_key(&expired_node));
        assert!(!directory.join("expired.json").exists());
        assert!(!directory.join("corrupt.json").exists());
    }

    #[tokio::test]
    async fn placement_lease_lock_excludes_another_handle() {
        let temporary = tempfile::tempdir().unwrap();
        let lock = lock_placement_leases(temporary.path()).await.unwrap();
        let path = placement_lease_root(temporary.path()).join("placement.lock");
        let second = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(second.try_lock().is_err());
        drop(lock);
        let third = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(third.try_lock().is_ok());
    }

    #[test]
    fn placement_leases_increase_advertised_concurrency_safely() {
        let node = NodeId::from_u128(52);
        let mut nodes = vec![NodeStatus {
            node,
            name: NodeName::new("builder"),
            capabilities: NodeCapabilities::default(),
            load: NodeLoad {
                active_turns: usize::MAX - 1,
                ..NodeLoad::default()
            },
            online: true,
        }];
        let leases = std::collections::HashMap::from([(node, 10)]);
        apply_placement_leases(&mut nodes, &leases);
        assert_eq!(nodes[0].load.active_turns, usize::MAX);
    }

    #[test]
    fn placement_leases_steer_the_next_workload_to_a_free_node() {
        let leased = NodeId::from_u128(54);
        let free = NodeId::from_u128(55);
        let status = |node, name| NodeStatus {
            node,
            name: NodeName::new(name),
            capabilities: NodeCapabilities::default(),
            load: NodeLoad::default(),
            online: true,
        };
        let mut nodes = vec![status(leased, "leased"), status(free, "free")];
        apply_placement_leases(&mut nodes, &std::collections::HashMap::from([(leased, 1)]));

        let outcome = hl_core::placement_outcome(&nodes, &PlacementConstraints::default()).unwrap();
        assert_eq!(outcome.decision.map(|decision| decision.node), Some(free));
    }

    #[test]
    fn peer_probe_refresh_replaces_stale_status() {
        let mut status = remote::DaemonPeerStatus {
            name: "builder".into(),
            endpoint: "ssh://builder".into(),
            node: None,
            node_name: None,
            connected: true,
            capabilities: None,
            load: None,
            sessions: Vec::new(),
            checked: chrono::Utc::now() - chrono::Duration::seconds(30),
            error: Some("stale".into()),
        };
        let node = NodeId::from_u128(42);
        let load = NodeLoad {
            active_turns: 2,
            sessions: 3,
            cpu_load: Some(0.25),
            ..NodeLoad::default()
        };
        apply_peer_probe(
            &mut status,
            Ok(remote::EngineServerFrame::HelloOk {
                protocol: remote::REMOTE_ENGINE_PROTOCOL,
                node,
                node_name: "builder-node".into(),
                latest_seq: 7,
                capabilities: NodeCapabilities::default(),
                load: load.clone(),
                sessions: Vec::new(),
                snapshot: None,
                epoch: None,
                session_summary_version: 0,
            }),
        );
        assert_eq!(status.node, Some(node));
        assert_eq!(status.node_name.as_deref(), Some("builder-node"));
        assert_eq!(status.load, Some(load));
        assert!(status.connected);
        assert_eq!(status.error, None);

        apply_peer_probe(&mut status, Err(eyre!("connection reset")));
        assert!(!status.connected);
        assert_eq!(status.error.as_deref(), Some("connection reset"));
    }

    #[tokio::test]
    async fn peer_probe_refresh_uses_live_connected_peers_only() {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = tokio::sync::mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = tokio::sync::mpsc::unbounded_channel();
        let node = NodeId::from_u128(43);
        let server = tokio::spawn(remote::serve_remote_engine(
            listener,
            "token".into(),
            node,
            "fresh-builder".into(),
            hl_engine::EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;

        let peers = vec![
            DaemonPeer {
                name: "builder".into(),
                endpoint,
                token: "token".into(),
            },
            DaemonPeer {
                name: "offline".into(),
                endpoint: "ssh://offline".into(),
                token: "token".into(),
            },
        ];
        let mut statuses = vec![
            remote::DaemonPeerStatus {
                name: "builder".into(),
                endpoint: peers[0].endpoint.clone(),
                node: None,
                node_name: None,
                connected: true,
                capabilities: None,
                load: None,
                sessions: Vec::new(),
                checked: chrono::Utc::now() - chrono::Duration::seconds(30),
                error: None,
            },
            remote::DaemonPeerStatus {
                name: "offline".into(),
                endpoint: peers[1].endpoint.clone(),
                node: None,
                node_name: None,
                connected: false,
                capabilities: None,
                load: None,
                sessions: Vec::new(),
                checked: chrono::Utc::now(),
                error: Some("already disconnected".into()),
            },
        ];
        refresh_connected_peer_statuses(&peers, &mut statuses).await;
        assert_eq!(statuses[0].node, Some(node));
        assert_eq!(statuses[0].node_name.as_deref(), Some("fresh-builder"));
        assert!(statuses[0].capabilities.is_some());
        assert!(statuses[0].load.is_some());
        assert_eq!(statuses[1].error.as_deref(), Some("already disconnected"));
        server.abort();
    }

    #[test]
    fn peer_placement_blockers_explain_missing_and_disconnected_peers() {
        let peer = DaemonPeer {
            name: "builder".into(),
            endpoint: "ssh://builder".into(),
            token: "token".into(),
        };
        assert_eq!(
            peer_placement_blocker(&peer, None),
            Some("builder has no reported status".into())
        );
        let disconnected = remote::DaemonPeerStatus {
            name: "builder".into(),
            endpoint: "ssh://builder".into(),
            node: None,
            node_name: None,
            connected: false,
            capabilities: None,
            load: None,
            sessions: Vec::new(),
            checked: chrono::Utc::now(),
            error: Some("connection refused".into()),
        };
        assert_eq!(
            peer_placement_blocker(&peer, Some(&disconnected)),
            Some("builder is disconnected (connection refused)".into())
        );
        let incomplete = remote::DaemonPeerStatus {
            connected: true,
            ..disconnected.clone()
        };
        assert_eq!(
            peer_placement_blocker(&peer, Some(&incomplete)),
            Some("builder has incomplete node status".into())
        );
    }

    #[test]
    fn discovered_ssh_endpoints_preserve_advertised_ports() {
        assert_eq!(
            discovered_ssh_endpoint("ssh://builder", "tcp://127.0.0.1:9999"),
            "ssh://builder/127.0.0.1:9999"
        );
        assert_eq!(
            discovered_ssh_endpoint("ssh://builder", "tcp://0.0.0.0:9999"),
            "ssh://builder/127.0.0.1:9999"
        );
    }

    #[test]
    fn tailscale_discovery_uses_online_peer_dns_names() {
        let status = r#"{
            "Peer": {
                "one": {"HostName":"builder","DNSName":"builder.tailnet.ts.net.","Online":true},
                "two": {"DNSName":"offline.tailnet.ts.net.","Online":false},
                "three": {"DNSName":"bad name.tailnet.ts.net.","Online":true}
            }
        }"#;
        assert_eq!(tailscale_dns_names(status), vec!["builder"]);
    }

    #[test]
    fn non_loopback_listen_requires_the_insecure_flag() {
        let public = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
        let error = require_loopback_or_insecure(public, false).unwrap_err();
        assert!(error.to_string().contains("not a loopback address"));
        assert!(require_loopback_or_insecure(public, true).is_ok());
        let v6 = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        assert!(require_loopback_or_insecure(v6, false).is_ok());
    }

    #[test]
    fn ssh_config_discovery_accepts_literal_host_aliases() {
        let hosts = ssh_config_hostnames(
            r#"
            Host builder gpu-1 *.example.com !bastion wild?
                HostName builder.example.com
            # Host ignored
            Host builder duplicate
            Include ~/.ssh/config.d/*
            Host
            Host bad%host
            "#,
        );
        assert_eq!(hosts, vec!["builder", "duplicate", "gpu-1"]);
    }

    #[test]
    fn daemon_peers_provide_unified_mux_endpoints() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "ssh://builder".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            peer_mux_endpoints(&paths, "builder"),
            Some((
                "ssh://builder/127.0.0.1:7412".to_owned(),
                Some("ssh://builder".to_owned())
            ))
        );
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "ssh://builder/10.0.0.2:9999".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            peer_mux_endpoints(&paths, "builder"),
            Some((
                "ssh://builder/10.0.0.2:9999".to_owned(),
                Some("ssh://builder".to_owned())
            ))
        );
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "tcp://builder:7412".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(peer_mux_endpoints(&paths, "builder"), None);
    }

    #[test]
    fn remote_node_endpoint_accepts_bare_and_registered_ssh_hosts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        assert_eq!(remote_node_endpoint(&paths, "builder"), "ssh://builder");
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "tcp://builder.example.com:7412".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            remote_node_endpoint(&paths, "builder"),
            "tcp://builder.example.com:7412"
        );
        assert_eq!(
            token_for_endpoint(&paths, "tcp://builder.example.com:7412").as_deref(),
            Some("token")
        );
        remote::write_daemon_peers(&paths.data.join("daemon"), &[]).unwrap();
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_string_pretty(&vec![hosts::RemoteHost {
                name: "builder".into(),
                endpoint: "ssh://user@example.com/127.0.0.1:7411".into(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: Some("ssh://user@example.com/127.0.0.1:9999".into()),
                token: None,
                tailscale: false,
            }])
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            remote_node_endpoint(&paths, "builder"),
            "ssh://user@example.com/127.0.0.1:9999"
        );
        assert_eq!(
            remote_node_endpoint(&paths, "ssh://user@example.com/127.0.0.1:9999"),
            "ssh://user@example.com/127.0.0.1:9999"
        );
    }

    #[test]
    fn daemon_command_help_names_are_stable() {
        use clap::CommandFactory;
        #[derive(clap::Parser)]
        struct TestArgs {
            #[command(subcommand)]
            command: DaemonCommand,
        }
        let help = format!("{:?}", TestArgs::command());
        assert!(help.contains("connect-info"));
    }

    #[test]
    fn plist_escapes_arguments_and_includes_daemon_command() {
        let paths = Paths {
            config: PathBuf::from("/tmp/hl config"),
            data: PathBuf::from("/tmp/hl data"),
        };
        let args = DaemonRunArgs {
            host: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port: 7411,
            scrollback: 2000,
            node_name: Some("Roy's Mac".into()),
            node_tag: vec!["macos".into()],
            tailscale: true,
            tailscale_auth: true,
            resize_policy: ResizePolicy::Smallest,
        };
        let argv = daemon_arguments(&paths, &args).unwrap();
        assert!(argv.iter().any(|arg| arg == Path::new("daemon")));
        assert!(argv.iter().any(|arg| arg == Path::new("Roy's Mac")));
        let plist = launchd_plist(
            LAUNCHD_LABEL,
            &argv,
            Path::new("/tmp/out.log"),
            Path::new("/tmp/err.log"),
        );
        assert!(plist.contains("RunAtLoad"));
        assert!(plist.contains("Roy&apos;s Mac"));
        assert!(plist.contains("--node-tag"));
        assert!(plist.contains("--tailscale"));
        assert!(plist.contains("smallest"));
    }

    #[test]
    fn tailscale_ipv4_parser_uses_the_first_nonempty_line() {
        assert_eq!(
            parse_tailscale_ipv4("\n100.64.1.2\n").unwrap(),
            IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 1, 2))
        );
        assert!(parse_tailscale_ipv4("not-an-ip").is_err());
        assert!(parse_tailscale_ipv4("").is_err());
    }

    #[test]
    fn endpoint_exposure_recognizes_tailscale_whois_addresses() {
        let tailscale = endpoint_check("tcp://100.64.1.2:7411", true);
        assert_eq!(tailscale.status, "pass");
        let public = endpoint_check("tcp://192.0.2.10:7411", true);
        assert_eq!(public.status, "warn");
        let no_auth = endpoint_check("tcp://100.64.1.2:7411", false);
        assert_eq!(no_auth.status, "warn");
        assert_eq!(
            endpoint_ip("tcp://[fd7a:115c:a1e0::1]:7411"),
            Some(IpAddr::V6("fd7a:115c:a1e0::1".parse().unwrap()))
        );
    }

    fn inferred_placement(selector: &str, requirements: &[&str]) -> Result<PlacementOptions> {
        let temporary = tempfile::tempdir().unwrap();
        let mut placement = PlacementOptions {
            requirements: requirements
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            ..PlacementOptions::default()
        };
        infer_account_placement(
            temporary.path().to_path_buf(),
            false,
            &mut placement,
            Some(selector),
        )?;
        Ok(placement)
    }

    #[test]
    fn exec_provider_account_infers_provider_placement() {
        let placement = inferred_placement("codex", &[]).unwrap();
        assert_eq!(placement.requirements, vec!["provider:codex"]);
    }

    #[test]
    fn exec_exact_account_infers_account_and_provider_placement() {
        let placement = inferred_placement("codex-alt", &[]).unwrap();
        assert_eq!(
            placement.requirements,
            vec!["provider:codex", "account:codex-alt"]
        );
        let display = inferred_placement("Codex Alt", &[]).unwrap();
        assert_eq!(display.requirements, placement.requirements);
    }

    #[test]
    fn exec_account_inference_preserves_matching_constraints() {
        let placement = inferred_placement(
            "codex-alt",
            &["provider:codex", "account:codex-alt", "tag:linux"],
        )
        .unwrap();
        assert_eq!(
            placement.requirements,
            vec!["provider:codex", "account:codex-alt", "tag:linux"]
        );
    }

    #[test]
    fn exec_account_inference_rejects_conflicting_constraints() {
        assert!(
            inferred_placement("codex-alt", &["provider:claude"])
                .unwrap_err()
                .to_string()
                .contains("conflicting with placement provider")
        );
        assert!(
            inferred_placement("codex-alt", &["account:codex-main"])
                .unwrap_err()
                .to_string()
                .contains("conflicting with placement account")
        );
    }

    #[test]
    fn xml_escapes_all_plist_metacharacters() {
        assert_eq!(xml_escape("<&>\"'"), "&lt;&amp;&gt;&quot;&apos;");
    }

    #[test]
    fn log_tail_is_bounded_and_preserves_recent_line_order() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("daemon.log");
        let input = (0..5000)
            .map(|line| format!("line-{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, input).unwrap();
        let tail = tail_text(&path, 3).unwrap();
        assert_eq!(tail, "line-4997\nline-4998\nline-4999");
    }

    #[test]
    fn daemon_logs_rotate_only_after_one_mebibyte() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temporary.path().join("config"),
            data: temporary.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let log = paths.data.join("daemon.log");
        std::fs::write(&log, vec![b'x'; 1024]).unwrap();
        assert_eq!(rotate_daemon_logs(&paths).unwrap(), 0);
        assert!(log.exists());
        std::fs::write(&log, vec![b'x'; 1024 * 1024 + 1]).unwrap();
        assert_eq!(rotate_daemon_logs(&paths).unwrap(), 1);
        assert!(!log.exists());
        assert_eq!(
            std::fs::metadata(paths.data.join("daemon.log.1"))
                .unwrap()
                .len(),
            1024 * 1024 + 1
        );
    }

    #[cfg(unix)]
    #[test]
    fn doctor_fix_repairs_state_file_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("server.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let unfixed = private_file_check(&path, false);
        assert_eq!(unfixed.status, "fail");
        assert!(unfixed.detail.contains("doctor --fix"));
        let fixed = private_file_check(&path, true);
        assert_eq!(fixed.status, "pass");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

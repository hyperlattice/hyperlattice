use crate::app::{Action, ActionSender};
use crate::hosts;
use crate::paths::Paths;
use crate::shell_flow::ShellFlow;
use crate::terminal as shell;
use hl_mux::client::MuxClient;
use hl_mux::model::{PaneStatus, SessionId};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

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
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PING_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Clone)]
struct RemoteConnection {
    client: Arc<MuxClient>,
    session: SessionId,
    pane: hl_mux::model::PaneId,
}

struct RemoteSharedState {
    connection: Option<RemoteConnection>,
    rows: u16,
    cols: u16,
    closed: bool,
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
                rows,
                cols,
                closed: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn connection(&self) -> Option<RemoteConnection> {
        self.state.lock().unwrap().connection.clone()
    }

    fn wait_connection(&self) -> Option<RemoteConnection> {
        let mut state = self.state.lock().unwrap();
        while state.connection.is_none() && !state.closed {
            state = self.changed.wait(state).unwrap();
        }
        if state.closed {
            None
        } else {
            state.connection.clone()
        }
    }

    fn set_connection(&self, connection: RemoteConnection) {
        let mut state = self.state.lock().unwrap();
        if !state.closed {
            state.connection = Some(connection);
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
        }
        drop(state);
        self.changed.notify_all();
    }

    fn resize(&self, rows: u16, cols: u16) {
        self.state.lock().unwrap().rows = rows;
        self.state.lock().unwrap().cols = cols;
    }

    fn size(&self) -> (u16, u16) {
        let state = self.state.lock().unwrap();
        (state.rows, state.cols)
    }

    fn close(&self) -> Option<RemoteConnection> {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        let connection = state.connection.take();
        drop(state);
        self.changed.notify_all();
        connection
    }

    fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }
}

pub(crate) struct RemoteShell {
    pub input: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    pub input_queued: Arc<AtomicUsize>,
    shared: Arc<RemoteShared>,
    task: tokio::task::JoinHandle<()>,
    kill_on_close: bool,
}

impl RemoteShell {
    pub fn resize(&self, rows: u16, cols: u16) {
        self.shared.resize(rows, cols);
        if let Some(connection) = self.shared.connection() {
            tokio::spawn(async move {
                let _ = connection
                    .client
                    .request(Request::ResizePane {
                        pane: connection.pane.to_string(),
                        session: Some(connection.session.to_string()),
                        rows,
                        cols,
                    })
                    .await;
            });
        }
    }

    pub fn kill(&self) {
        if let Some(connection) = self.shared.connection() {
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
    }

    pub fn close(&mut self) {
        let kill = self.kill_on_close;
        let connection = self.shared.close();
        self.task.abort();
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
    cwd: Option<PathBuf>,
    rows: u16,
    cols: u16,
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
        for bytes in queued {
            writer_queued.fetch_sub(1, Ordering::Relaxed);
            loop {
                let Some(connection) = input_shared.wait_connection() else {
                    return;
                };
                let client = Arc::clone(&connection.client);
                let result = runtime.block_on(connection.client.input(&connection.pane, &bytes));
                if result.is_ok() {
                    break;
                }
                input_shared.clear_connection(&client);
            }
        }
    });
    let kill_on_close = matches!(host, ShellHost::Remote(_));
    let task_shared = Arc::clone(&shared);
    let task = tokio::spawn(remote_shell_task(
        pane,
        host,
        cwd,
        actions,
        paths,
        task_shared,
        flow,
    ));
    RemoteShell {
        input: Some(input),
        input_queued,
        shared,
        task,
        kill_on_close,
    }
}

enum WatchOutcome {
    Ended,
    Disconnected,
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

async fn connect_remote(
    host: &ShellHost,
    cwd: Option<&PathBuf>,
    ids: Option<&(SessionId, hl_mux::model::PaneId)>,
    shared: &Arc<RemoteShared>,
    paths: &Paths,
) -> eyre::Result<(
    Arc<MuxClient>,
    mpsc::Receiver<(String, bytes::Bytes)>,
    RemoteConnection,
    Option<Vec<u8>>,
    Option<i32>,
)> {
    let client = match host {
        ShellHost::Local => {
            let root = paths.data.join("mux");
            Arc::new(
                tokio::time::timeout(CONNECT_TIMEOUT, MuxClient::connect_root(&root, true))
                    .await??,
            )
        }
        ShellHost::Remote(host) => {
            let endpoint = hosts::resolve(paths, host)?;
            Arc::new(
                tokio::time::timeout(CONNECT_TIMEOUT, MuxClient::connect_ssh(&endpoint)).await??,
            )
        }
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
    let ids = reattached.as_ref().or(ids);
    if let Some((session, pane)) = ids {
        client
            .request(Request::ResizePane {
                pane: pane.to_string(),
                session: Some(session.to_string()),
                rows,
                cols,
            })
            .await?;
        let Response::Capture(baseline) = client
            .request(Request::StreamPane {
                pane: pane.to_string(),
                session: Some(session.to_string()),
            })
            .await?
        else {
            eyre::bail!("unexpected remote stream response");
        };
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
        return Ok((client, outputs, connection, Some(bytes), status));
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
                scrollback: None,
                rows: Some(rows),
                cols: Some(cols),
                stream_output: true,
                resume: false,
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
    let connection = RemoteConnection {
        client: Arc::clone(&client),
        session: created.session_id,
        pane,
    };
    Ok((client, outputs, connection, None, None))
}

async fn watch_remote(
    pane: shell::PaneId,
    client: Arc<MuxClient>,
    connection: &RemoteConnection,
    mut outputs: mpsc::Receiver<(String, bytes::Bytes)>,
    actions: ActionSender,
    flow: Arc<ShellFlow>,
) -> WatchOutcome {
    let mut events = client.events();
    let pane_id = connection.pane.to_string();
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.tick().await;
    loop {
        tokio::select! {
            output = outputs.recv() => {
                match output {
                    Some((id, bytes)) => {
                        if id != pane_id {
                            continue;
                        }
                        if bytes.is_empty() {
                            let status = inspect_exit_status(&client, connection).await;
                            let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, status)));
                            let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
                            return WatchOutcome::Ended;
                        }
                        let len = bytes.len();
                        if !flow.take_async(len).await {
                            return WatchOutcome::Disconnected;
                        }
                        // Copy into a recycled flow-control buffer so steady-state
                        // streaming does not allocate a fresh vector per chunk; the
                        // terminal returns the buffer through the acknowledge path.
                        let mut buffer = flow.buffer();
                        if buffer.len() < len {
                            buffer.resize(len, 0);
                        }
                        buffer[..len].copy_from_slice(&bytes);
                        buffer.truncate(len);
                        if actions
                            .send(Action::Terminal(shell::Msg::Output {
                                pane,
                                bytes: buffer,
                                len,
                            }))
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
                    Err(broadcast::error::RecvError::Closed) => return WatchOutcome::Disconnected,
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    _ => {}
                }
            }
            _ = ping.tick() => {
                let request = client.request(Request::Ping);
                let healthy = matches!(
                    tokio::time::timeout(PING_TIMEOUT, request).await,
                    Ok(Ok(Response::Pong))
                );
                if !healthy {
                    return WatchOutcome::Disconnected;
                }
            }
        }
    }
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

async fn remote_shell_task(
    pane: shell::PaneId,
    host: ShellHost,
    cwd: Option<PathBuf>,
    actions: ActionSender,
    paths: Paths,
    shared: Arc<RemoteShared>,
    flow: Arc<ShellFlow>,
) {
    let mut ids: Option<(SessionId, hl_mux::model::PaneId)> = None;
    let mut reconnect_delay = Duration::from_millis(100);
    let mut reported_error = false;
    loop {
        if shared.closed() {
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
        let established = connect_remote(&host, cwd.as_ref(), ids.as_ref(), &shared, &paths).await;
        let (client, outputs, connection, baseline, initial_status) = match established {
            Ok(established) => established,
            Err(error) => {
                if ids.is_none() && !reported_error {
                    let _ = actions.send(Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Warning,
                        text: format!("Could not open shell on {}: {error}", host.describe()),
                    }));
                    reported_error = true;
                }
                if ids.is_none() {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                } else {
                    tokio::time::sleep(reconnect_delay).await;
                    reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(2));
                }
                continue;
            }
        };
        reconnect_delay = Duration::from_millis(100);
        if ids.is_none() {
            ids = Some((connection.session.clone(), connection.pane.clone()));
        }
        shared.set_connection(connection.clone());
        let _ = actions.send(Action::Terminal(shell::Msg::Connection {
            pane,
            connection: shell::PaneConnection::Live,
        }));
        if let Some(bytes) = baseline {
            let _ = actions.send(Action::Terminal(shell::Msg::Resync { pane, bytes }));
        }
        if let Some(status) = initial_status.and_then(|status| u32::try_from(status).ok()) {
            let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, Some(status))));
            let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
            break;
        }
        match watch_remote(
            pane,
            Arc::clone(&client),
            &connection,
            outputs,
            actions.clone(),
            Arc::clone(&flow),
        )
        .await
        {
            WatchOutcome::Ended => break,
            WatchOutcome::Disconnected => {
                shared.clear_connection(&client);
            }
        }
    }
}

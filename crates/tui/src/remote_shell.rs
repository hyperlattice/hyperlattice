use crate::app::{Action, ActionSender};
use crate::hosts;
use crate::paths::Paths;
use crate::shell_flow::ShellFlow;
use crate::terminal as shell;
use hl_mux::client::MuxClient;
use hl_mux::model::{PaneStatus, SessionId};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PING_TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Clone)]
struct RemoteConnection {
    client: Arc<MuxClient>,
    _stream_client: Option<Arc<MuxClient>>,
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

pub(crate) struct LocalMuxShell {
    pub input: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    pub input_queued: Arc<AtomicUsize>,
    shared: Arc<RemoteShared>,
    task: tokio::task::JoinHandle<()>,
}

impl LocalMuxShell {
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

    pub fn close(&mut self) {
        let connection = self.shared.close();
        self.task.abort();
        if let Some(connection) = connection {
            tokio::spawn(async move {
                let _ = connection
                    .client
                    .request(Request::KillSessions {
                        targets: vec![connection.session.to_string()],
                    })
                    .await;
            });
        }
    }
}

pub(crate) struct RemoteShell {
    pub input: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    pub input_queued: Arc<AtomicUsize>,
    shared: Arc<RemoteShared>,
    task: tokio::task::JoinHandle<()>,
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

    pub fn close(&mut self) {
        let connection = self.shared.close();
        self.task.abort();
        if let Some(connection) = connection {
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

fn spawn_input_writer(
    shared: Arc<RemoteShared>,
    queued: std::sync::mpsc::Receiver<Vec<u8>>,
    input_queued: Arc<AtomicUsize>,
    runtime: tokio::runtime::Handle,
) {
    std::thread::spawn(move || {
        for bytes in queued {
            input_queued.fetch_sub(1, Ordering::Relaxed);
            loop {
                let Some(connection) = shared.wait_connection() else {
                    return;
                };
                let client = Arc::clone(&connection.client);
                let result = runtime.block_on(connection.client.input(&connection.pane, &bytes));
                if result.is_ok() {
                    break;
                }
                shared.clear_connection(&client);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_remote_shell(
    pane: shell::PaneId,
    host: String,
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
    spawn_input_writer(
        Arc::clone(&shared),
        queued,
        Arc::clone(&input_queued),
        tokio::runtime::Handle::current(),
    );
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
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn open_local_mux_shell(
    pane: shell::PaneId,
    cwd: Option<PathBuf>,
    rows: u16,
    cols: u16,
    mux_root: PathBuf,
    actions: ActionSender,
    queue_chunks: usize,
    flow: Arc<ShellFlow>,
) -> LocalMuxShell {
    let shared = Arc::new(RemoteShared::new(rows, cols));
    let (input, queued) = std::sync::mpsc::sync_channel::<Vec<u8>>(queue_chunks);
    let input_queued = Arc::new(AtomicUsize::new(0));
    spawn_input_writer(
        Arc::clone(&shared),
        queued,
        Arc::clone(&input_queued),
        tokio::runtime::Handle::current(),
    );
    let task = tokio::spawn(local_mux_shell_task(
        pane,
        cwd,
        rows,
        cols,
        mux_root,
        actions,
        Arc::clone(&shared),
        flow,
    ));
    LocalMuxShell {
        input: Some(input),
        input_queued,
        shared,
        task,
    }
}

async fn connect_local_mux(
    cwd: Option<&PathBuf>,
    rows: u16,
    cols: u16,
    mux_root: &std::path::Path,
    host: &str,
) -> eyre::Result<(
    Arc<MuxClient>,
    mpsc::Receiver<(String, bytes::Bytes)>,
    RemoteConnection,
)> {
    let client = Arc::new(MuxClient::connect_root(mux_root, true).await?);
    let stream_client = Arc::new(MuxClient::connect_root(mux_root, false).await?);
    let outputs = stream_client.outputs();
    let Response::CreatedSession(created) = stream_client
        .request(Request::NewSession {
            label: Some(format!("hyperlattice-terminal-{host}")),
            window_label: None,
            spawn: SpawnRequest {
                argv: Vec::new(),
                cwd: cwd.map(|path| path.display().to_string()),
                keep_open: true,
                resume: false,
                shell: None,
                shell_none: false,
                interactive: false,
                env: Vec::new(),
                label: Some(format!("terminal {host}")),
                scrollback: Some(0),
                rows: Some(rows),
                cols: Some(cols),
                stream_output: true,
                client_terminal: true,
            },
        })
        .await?
    else {
        eyre::bail!("unexpected local mux spawn response");
    };
    let pane = created
        .pane_ids
        .first()
        .cloned()
        .ok_or_else(|| eyre::eyre!("local mux did not create a pane"))?;
    let connection = RemoteConnection {
        client: Arc::clone(&client),
        _stream_client: Some(stream_client),
        session: created.session_id,
        pane,
    };
    Ok((client, outputs, connection))
}

#[allow(clippy::too_many_arguments)]
async fn local_mux_shell_task(
    pane: shell::PaneId,
    cwd: Option<PathBuf>,
    rows: u16,
    cols: u16,
    mux_root: PathBuf,
    actions: ActionSender,
    shared: Arc<RemoteShared>,
    flow: Arc<ShellFlow>,
) {
    let _ = actions.send(Action::Terminal(shell::Msg::Connection {
        pane,
        connection: shell::PaneConnection::Connecting,
    }));
    let host = pane.number().to_string();
    let established = connect_local_mux(cwd.as_ref(), rows, cols, &mux_root, &host).await;
    let (client, outputs, connection) = match established {
        Ok(established) => established,
        Err(error) => {
            let _ = actions.send(Action::Notify(hl_core::Notice {
                level: hl_core::NoticeLevel::Warning,
                text: format!(
                    "Could not open a mux-backed shell: {error}. Set HYPERLATTICE_SHELL_BACKEND=direct to use direct terminals."
                ),
            }));
            let _ = actions.send(Action::Terminal(shell::Msg::BackendFailed { pane }));
            let _ = shared.close();
            return;
        }
    };
    if matches!(
        watch_remote(
            pane,
            Arc::clone(&client),
            &connection,
            outputs,
            actions.clone(),
            flow,
            Some(Arc::clone(&shared)),
        )
        .await,
        WatchOutcome::Disconnected
    ) && !shared.closed()
    {
        let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
        let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
    }
    if shared.connection().is_none() {
        let _ = shared.close();
    }
}

enum WatchOutcome {
    Ended,
    Disconnected,
}

async fn connect_remote(
    host: &str,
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
    let endpoint = hosts::resolve(paths, host)?;
    let client =
        Arc::new(tokio::time::timeout(CONNECT_TIMEOUT, MuxClient::connect_ssh(&endpoint)).await??);
    let outputs = client.outputs();
    let (rows, cols) = shared.size();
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
            _stream_client: None,
            session: session.clone(),
            pane: pane.clone(),
        };
        return Ok((client, outputs, connection, Some(bytes), status));
    }

    let Response::CreatedSession(created) = client
        .request(Request::NewSession {
            label: Some(format!("hyperlattice-remote-{host}")),
            window_label: Some(host.to_owned()),
            spawn: SpawnRequest {
                argv: Vec::new(),
                cwd: cwd.map(|path| path.display().to_string()),
                keep_open: true,
                shell: None,
                shell_none: false,
                interactive: false,
                env: Vec::new(),
                label: Some(host.to_owned()),
                scrollback: None,
                rows: Some(rows),
                cols: Some(cols),
                stream_output: true,
                client_terminal: false,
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
    let connection = RemoteConnection {
        client: Arc::clone(&client),
        _stream_client: None,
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
    mut activate_on_output: Option<Arc<RemoteShared>>,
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
                        if let Some(shared) = activate_on_output.take() {
                            shared.set_connection(connection.clone());
                            let _ = actions.send(Action::Terminal(shell::Msg::Connection {
                                pane,
                                connection: shell::PaneConnection::Live,
                            }));
                        }
                        let len = bytes.len();
                        if !flow.take_async(len).await {
                            return WatchOutcome::Disconnected;
                        }
                        if actions
                            .send(Action::Terminal(shell::Msg::Output {
                                pane,
                                bytes: bytes.to_vec(),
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
    for _ in 0..20 {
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
            PaneStatus::Exited(code) => return u32::try_from(code).ok(),
            PaneStatus::Running => tokio::time::sleep(Duration::from_millis(5)).await,
            PaneStatus::Closed => return None,
        }
    }
    None
}

async fn remote_shell_task(
    pane: shell::PaneId,
    host: String,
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
                        text: format!("Could not open remote shell on {host}: {error}"),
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
            None,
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

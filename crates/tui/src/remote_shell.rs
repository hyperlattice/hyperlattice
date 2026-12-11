use crate::app::{Action, ActionSender};
use crate::hosts;
use crate::paths::Paths;
use crate::shell_flow::ShellFlow;
use crate::terminal as shell;
use hl_mux::client::{MuxClient, OutputChunk};
use hl_mux::model::{PaneId, PaneStatus, SessionInspection};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const PING_TIMEOUT: Duration = Duration::from_millis(1500);

fn note_stream_position(position: &AtomicU64, offset: u64) {
    position.fetch_max(offset, Ordering::Relaxed);
}

fn note_initial_stream_position(position: &AtomicU64, offset: u64, resync: bool) {
    if resync {
        position.store(offset, Ordering::Relaxed);
    } else {
        note_stream_position(position, offset);
    }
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
    owns_remote: bool,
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
                        session: None,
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
        if self.owns_remote
            && let Some(connection) = connection
        {
            tokio::spawn(async move {
                let _ = connection
                    .client
                    .request(Request::ClosePanes {
                        targets: vec![connection.pane.to_string()],
                        session: None,
                    })
                    .await;
            });
        }
    }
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
    let owns_remote = split_attach_host(&host).is_none();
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
        owns_remote,
    }
}

enum WatchOutcome {
    Ended,
    Disconnected,
}

enum RemoteInitialOutput {
    Resync(bytes::Bytes),
    Replay(bytes::Bytes),
}

async fn stream_existing_pane(
    client: &Arc<MuxClient>,
    session: Option<&str>,
    pane_target: &str,
    rows: u16,
    cols: u16,
    after: Option<u64>,
) -> eyre::Result<(
    RemoteConnection,
    Option<RemoteInitialOutput>,
    Option<u64>,
    Option<i32>,
)> {
    let Response::Capture(baseline) = client
        .request(Request::StreamPane {
            pane: pane_target.to_owned(),
            session: session.map(str::to_owned),
            rows: Some(rows),
            cols: Some(cols),
            compressed: true,
            after,
        })
        .await?
    else {
        eyre::bail!("unexpected remote stream response");
    };
    let bytes = baseline
        .decode_bytes_shared()
        .ok_or_else(|| eyre::eyre!("invalid remote baseline encoding"))?;
    let initial = if baseline.resumed {
        RemoteInitialOutput::Replay(bytes)
    } else {
        RemoteInitialOutput::Resync(bytes)
    };
    let status = match baseline.status {
        PaneStatus::Exited(code) => Some(code),
        PaneStatus::Running | PaneStatus::Closed => None,
    };
    let connection = RemoteConnection {
        client: Arc::clone(client),
        pane: baseline.pane.clone(),
    };
    Ok((connection, Some(initial), baseline.output_offset, status))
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

fn attach_stream_targets(session_target: &str) -> eyre::Result<(Option<String>, String)> {
    let mut parts = session_target.split('/');
    let session = parts.next().unwrap_or("");
    let pane = parts.next();
    if parts.next().is_some() || pane == Some("") {
        eyre::bail!("invalid remote pane target; use <session>/<pane>");
    }
    Ok((
        (!session.is_empty()).then(|| session.to_owned()),
        pane.unwrap_or("").to_owned(),
    ))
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

async fn connect_remote(
    host: &str,
    cwd: Option<&PathBuf>,
    ids: Option<&hl_mux::model::PaneId>,
    after: Option<u64>,
    shared: &Arc<RemoteShared>,
    paths: &Paths,
) -> eyre::Result<(
    Arc<MuxClient>,
    mpsc::Receiver<OutputChunk>,
    RemoteConnection,
    Option<RemoteInitialOutput>,
    Option<u64>,
    Option<i32>,
)> {
    let host_name = endpoint_host(host);
    let attach_session = split_attach_host(host).map(|(_, session)| session);
    let client = if attach_session.is_some() && host_name == "local" {
        Arc::new(
            tokio::time::timeout(
                CONNECT_TIMEOUT,
                MuxClient::connect_root(&paths.data.join("mux"), true),
            )
            .await??,
        )
    } else {
        let endpoint = hosts::resolve(paths, host_name)?;
        let connect_timeout = if endpoint.endpoint.starts_with("ssh://") {
            CONNECT_TIMEOUT
        } else {
            Duration::from_secs(3)
        };
        Arc::new(
            tokio::time::timeout(
                connect_timeout,
                hosts::connect_remote_host(&endpoint, false),
            )
            .await??,
        )
    };
    let outputs = client.outputs();
    let (rows, cols) = shared.size();
    if let Some(pane) = ids {
        let (connection, initial, output_offset, status) =
            stream_existing_pane(&client, None, pane.as_str(), rows, cols, after).await?;
        return Ok((client, outputs, connection, initial, output_offset, status));
    }

    if let Some(session_target) = attach_session {
        let session_target = session_target.to_owned();
        let (session, pane_target) = attach_stream_targets(&session_target)?;
        if client.supports_capability(hl_mux::wire::CAPABILITY_STREAM_ATTACH) {
            let streamed =
                stream_existing_pane(&client, session.as_deref(), &pane_target, rows, cols, after)
                    .await;
            let streamed = match streamed {
                Err(error) if error.to_string().contains("specify a session") => {
                    match inspect_session_for_attach(&client, session.as_deref().unwrap_or(""))
                        .await
                    {
                        Err(choice_error) => Err(choice_error),
                        Ok(_) => Err(error),
                    }
                }
                other => other,
            };
            let (connection, initial, output_offset, status) = streamed?;
            return Ok((client, outputs, connection, initial, output_offset, status));
        }
        let inspection_target = session_target.split('/').next().unwrap_or("");
        let inspection = inspect_session_for_attach(&client, inspection_target).await?;
        let pane = select_attach_pane(&inspection, &session_target)?;
        let (connection, initial, output_offset, status) = stream_existing_pane(
            &client,
            Some(inspection.session.id.as_str()),
            pane.as_str(),
            rows,
            cols,
            after,
        )
        .await?;
        return Ok((client, outputs, connection, initial, output_offset, status));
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
                scrollback: Some(0),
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
    let connection = RemoteConnection {
        client: Arc::clone(&client),
        pane,
    };
    Ok((client, outputs, connection, None, Some(0), None))
}

#[allow(clippy::too_many_arguments)]
async fn watch_remote(
    pane: shell::PaneId,
    client: Arc<MuxClient>,
    connection: &RemoteConnection,
    mut outputs: mpsc::Receiver<OutputChunk>,
    actions: ActionSender,
    flow: Arc<ShellFlow>,
    initial_output_offset: Option<u64>,
    stream_position: Arc<AtomicU64>,
) -> WatchOutcome {
    let mut events = client.events();
    let pane_id = connection.pane.to_string();
    let mut expected_output_offset = initial_output_offset;
    if let Some(offset) = initial_output_offset {
        note_stream_position(&stream_position, offset);
    }
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.tick().await;
    loop {
        tokio::select! {
            output = outputs.recv() => {
                match output {
                    Some(chunk) => {
                        if chunk.pane != pane_id {
                            continue;
                        }
                        let Some(mut bytes) = chunk.bytes() else {
                            if chunk.offset.is_some() {
                                let Some(resynced) = resync_remote(pane, &client, connection, &actions, expected_output_offset, &flow).await else {
                                    return WatchOutcome::Disconnected;
                                };
                                expected_output_offset = Some(resynced);
                            }
                            continue;
                        };
                        let end_of_stream = bytes.is_empty();
                        if std::env::var_os("HL_DEBUG_REMOTE").is_some() {
                            eprintln!("chunk offset={:?} len={} expected={:?}", chunk.offset, bytes.len(), expected_output_offset);
                        }
                        if let Some(offset) = chunk.offset {
                            if Some(offset) > expected_output_offset {
                                if std::env::var_os("HL_DEBUG_REMOTE").is_some() {
                                    eprintln!("resync before offset={offset} expected={expected_output_offset:?}");
                                }
                                let Some(resynced) = resync_remote(pane, &client, connection, &actions, expected_output_offset, &flow).await else {
                                    return WatchOutcome::Disconnected;
                                };
                                expected_output_offset = Some(resynced);
                            }
                            if !end_of_stream && let Some(expected) = expected_output_offset {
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
                            }
                        }
                        if let Some(expected) = expected_output_offset {
                            note_stream_position(&stream_position, expected);
                        }
                        if end_of_stream {
                            if std::env::var_os("HL_DEBUG_REMOTE").is_some() {
                                eprintln!("eof offset={:?} expected={:?}", chunk.offset, expected_output_offset);
                            }
                            let status = inspect_exit_status(&client, connection).await;
                            let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, status)));
                            let _ = actions.send(Action::Terminal(shell::Msg::Drained(pane)));
                            return WatchOutcome::Ended;
                        }
                        let len = bytes.len();
                        if !flow.take_async(len).await {
                            return WatchOutcome::Disconnected;
                        }
                        if actions
                            .send(Action::Terminal(shell::Msg::Output {
                                pane,
                                bytes,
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

async fn resync_remote(
    pane: shell::PaneId,
    client: &Arc<MuxClient>,
    connection: &RemoteConnection,
    actions: &ActionSender,
    after: Option<u64>,
    flow: &ShellFlow,
) -> Option<u64> {
    let _ = actions.send(Action::Terminal(shell::Msg::Connection {
        pane,
        connection: shell::PaneConnection::Syncing,
    }));
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        client.request(Request::StreamPane {
            pane: connection.pane.to_string(),
            session: None,
            rows: None,
            cols: None,
            compressed: true,
            after,
        }),
    )
    .await
    .ok()?
    .ok()?;
    let Response::Capture(baseline) = response else {
        return None;
    };
    let bytes = baseline.decode_bytes_shared()?;
    let output_offset = baseline.output_offset?;
    if baseline.resumed {
        if !bytes.is_empty() {
            let len = bytes.len();
            if !flow.take_async(len).await {
                return None;
            }
            let _ = actions.send(Action::Terminal(shell::Msg::Output { pane, bytes, len }));
        }
    } else {
        let _ = actions.send(Action::Terminal(shell::Msg::Resync { pane, bytes }));
    }
    let _ = actions.send(Action::Terminal(shell::Msg::Connection {
        pane,
        connection: shell::PaneConnection::Live,
    }));
    Some(output_offset)
}

async fn inspect_exit_status(
    client: &Arc<MuxClient>,
    connection: &RemoteConnection,
) -> Option<u32> {
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        client.request(Request::InspectPane {
            target: connection.pane.to_string(),
            session: None,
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
    host: String,
    cwd: Option<PathBuf>,
    actions: ActionSender,
    paths: Paths,
    shared: Arc<RemoteShared>,
    flow: Arc<ShellFlow>,
) {
    let mut ids: Option<hl_mux::model::PaneId> = None;
    let attach_mode = split_attach_host(&host).is_some();
    let stream_position = Arc::new(AtomicU64::new(0));
    let mut reconnect_delay = Duration::from_millis(100);
    let mut initial_connect_delay = Duration::from_millis(500);
    let mut reported_error = false;
    let mut attach_hinted = false;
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
        let after = ids
            .as_ref()
            .map(|_| stream_position.load(Ordering::Relaxed));
        let established =
            connect_remote(&host, cwd.as_ref(), ids.as_ref(), after, &shared, &paths).await;
        let (client, outputs, connection, baseline, output_offset, initial_status) =
            match established {
                Ok(established) => established,
                Err(error) => {
                    if ids.is_some() && remote_target_missing(&error) {
                        let _ = actions.send(Action::Notify(hl_core::Notice {
                            level: hl_core::NoticeLevel::Warning,
                            text: format!(
                                "Remote pane on {host} no longer exists; the remote mux may have restarted"
                            ),
                        }));
                        let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                        break;
                    }
                    if ids.is_none() && attach_mode && remote_attach_target_fatal(&error) {
                        let _ = actions.send(Action::Notify(hl_core::Notice {
                            level: hl_core::NoticeLevel::Warning,
                            text: format!("Could not attach on {host}: {error}"),
                        }));
                        let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                        break;
                    }
                    if ids.is_none() && !reported_error {
                        let _ = actions.send(Action::Notify(hl_core::Notice {
                            level: hl_core::NoticeLevel::Warning,
                            text: format!("Could not open remote shell on {host}: {error}"),
                        }));
                        reported_error = true;
                    }
                    let known_host = (attach_mode && endpoint_host(&host) == "local")
                        || hosts::resolve(&paths, endpoint_host(&host)).is_ok();
                    if ids.is_none() && !known_host {
                        let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                        break;
                    }
                    if ids.is_none() {
                        tokio::time::sleep(initial_connect_delay).await;
                        initial_connect_delay =
                            (initial_connect_delay * 2).min(Duration::from_secs(2));
                    } else {
                        tokio::time::sleep(reconnect_delay).await;
                        reconnect_delay = (reconnect_delay * 2).min(Duration::from_secs(2));
                    }
                    continue;
                }
            };
        initial_connect_delay = Duration::from_millis(500);
        let connected_at = Instant::now();
        if ids.is_none() {
            ids = Some(connection.pane.clone());
        }
        shared.set_connection(connection.clone());
        let reset_stream_position = matches!(baseline, Some(RemoteInitialOutput::Resync(_)));
        if let Some(offset) = output_offset {
            note_initial_stream_position(&stream_position, offset, reset_stream_position);
        }
        if let Some(initial) = baseline {
            match initial {
                RemoteInitialOutput::Resync(bytes) => {
                    let _ = actions.send(Action::Terminal(shell::Msg::Resync { pane, bytes }));
                }
                RemoteInitialOutput::Replay(bytes) => {
                    if !bytes.is_empty() {
                        let len = bytes.len();
                        if !flow.take_async(len).await {
                            break;
                        }
                        let _ =
                            actions.send(Action::Terminal(shell::Msg::Output { pane, bytes, len }));
                    }
                }
            }
        }
        let _ = actions.send(Action::Terminal(shell::Msg::Connection {
            pane,
            connection: shell::PaneConnection::Live,
        }));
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
            Arc::clone(&client),
            &connection,
            outputs,
            actions.clone(),
            Arc::clone(&flow),
            output_offset,
            Arc::clone(&stream_position),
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
    use hl_mux::server::run_server;
    use hl_mux::wire::{CreatedSession, SpawnRequest};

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
            stream_output: true,
        }
    }

    async fn create_sleep_session(client: &MuxClient, label: &str) -> CreatedSession {
        let Response::CreatedSession(created) = client
            .request(Request::NewSession {
                label: Some(label.into()),
                window_label: None,
                spawn: sleep_spawn(),
            })
            .await
            .unwrap()
        else {
            panic!("unexpected response");
        };
        created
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
    fn attach_stream_targets_parse_optional_session_and_pane() {
        assert_eq!(attach_stream_targets("").unwrap(), (None, String::new()));
        assert_eq!(
            attach_stream_targets("abc123").unwrap(),
            (Some("abc123".into()), String::new())
        );
        assert_eq!(
            attach_stream_targets("abc123/def456").unwrap(),
            (Some("abc123".into()), "def456".into())
        );
        assert_eq!(
            attach_stream_targets("/def456").unwrap(),
            (None, "def456".into())
        );
        assert!(attach_stream_targets("abc123/").is_err());
        assert!(attach_stream_targets("abc123/def456/extra").is_err());
    }

    #[test]
    fn full_stream_resync_rewinds_the_resume_position() {
        let position = AtomicU64::new(1_000);
        note_initial_stream_position(&position, 1_020, false);
        assert_eq!(position.load(Ordering::Relaxed), 1_020);
        note_initial_stream_position(&position, 12, true);
        assert_eq!(position.load(Ordering::Relaxed), 12);
        note_initial_stream_position(&position, 8, false);
        assert_eq!(position.load(Ordering::Relaxed), 12);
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
    async fn unregistered_remote_host_exits_instead_of_retrying_forever() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let (actions, mut received) = tokio::sync::mpsc::unbounded_channel();
        let pane = shell::PaneId::from_number(1);
        let task = tokio::spawn(remote_shell_task(
            pane,
            "missing-node".into(),
            None,
            actions,
            paths,
            Arc::new(RemoteShared::new(24, 80)),
            Arc::new(ShellFlow::new()),
        ));
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let exited = loop {
            let Some(action) = received.recv().await else {
                panic!("remote shell actions closed before exit");
            };
            if matches!(action, Action::Terminal(shell::Msg::Exited(id, None)) if id == pane) {
                break true;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "unregistered remote host did not exit"
            );
        };
        assert!(exited);
        task.await.unwrap();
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
            "local@".to_owned(),
            None,
            24,
            80,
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
            "local@".into(),
            None,
            actions,
            paths,
            Arc::new(RemoteShared::new(24, 80)),
            Arc::new(ShellFlow::new()),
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
                        let final_output =
                            String::from_utf8_lossy(&bytes).contains("REMOTE_RESYNC_DONE");
                        consumer_flow.finish(bytes);
                        consumer_seen.lock().unwrap().1 |= final_output;
                    }
                    Action::Terminal(shell::Msg::Connection {
                        connection: shell::PaneConnection::Syncing,
                        ..
                    }) => {
                        consumer_seen.lock().unwrap().0 = true;
                    }
                    Action::Terminal(shell::Msg::Resync { bytes, .. }) => {
                        let mut seen = consumer_seen.lock().unwrap();
                        seen.0 = true;
                        seen.1 |= String::from_utf8_lossy(&bytes).contains("REMOTE_RESYNC_DONE");
                    }
                    _ => {}
                }
            }
        });
        let outcome = watch_remote(
            shell::PaneId::from_number(1),
            client,
            &connection,
            outputs,
            actions,
            flow,
            Some(0),
            Arc::new(AtomicU64::new(0)),
        )
        .await;
        assert!(matches!(outcome, WatchOutcome::Ended));
        consumer.await.unwrap();

        let (resynced, final_output) = *seen.lock().unwrap();
        assert!(resynced, "congested stream did not resynchronize");
        assert!(final_output, "resync baseline missed final output");
    }
}

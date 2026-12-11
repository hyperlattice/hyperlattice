use crate::app::{Action, ActionSender};
use crate::hosts;
use crate::paths::Paths;
use crate::shell_flow::ShellFlow;
use crate::terminal as shell;
use hl_mux::client::{MuxClient, OutputChunk};
use hl_mux::model::{PaneStatus, SessionId};
use hl_mux::wire::{Request, Response, SpawnRequest};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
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

enum WatchOutcome {
    Ended,
    Disconnected,
}

enum RemoteInitialOutput {
    Resync(bytes::Bytes),
    Replay(bytes::Bytes),
}

async fn connect_remote(
    host: &str,
    cwd: Option<&PathBuf>,
    ids: Option<&(SessionId, hl_mux::model::PaneId)>,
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
    let endpoint = hosts::resolve(paths, host)?;
    let client = Arc::new(
        tokio::time::timeout(
            CONNECT_TIMEOUT,
            hosts::connect_remote_host(&endpoint, false),
        )
        .await??,
    );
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
            client: Arc::clone(&client),
            session: session.clone(),
            pane: pane.clone(),
        };
        return Ok((
            client,
            outputs,
            connection,
            Some(initial),
            baseline.output_offset,
            status,
        ));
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
        session: created.session_id,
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
            session: Some(connection.session.to_string()),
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
    host: String,
    cwd: Option<PathBuf>,
    actions: ActionSender,
    paths: Paths,
    shared: Arc<RemoteShared>,
    flow: Arc<ShellFlow>,
) {
    let mut ids: Option<(SessionId, hl_mux::model::PaneId)> = None;
    let stream_position = Arc::new(AtomicU64::new(0));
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
                    if ids.is_none() && !reported_error {
                        let _ = actions.send(Action::Notify(hl_core::Notice {
                            level: hl_core::NoticeLevel::Warning,
                            text: format!("Could not open remote shell on {host}: {error}"),
                        }));
                        reported_error = true;
                    }
                    if ids.is_none() && hosts::resolve(&paths, &host).is_err() {
                        let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                        break;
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
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_mux::server::run_server;
    use hl_mux::wire::SpawnRequest;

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

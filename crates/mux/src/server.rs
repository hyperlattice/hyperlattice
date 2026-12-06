use crate::model::{
    CaptureFormat, DEFAULT_COLS, DEFAULT_ROWS, Event, Layout, MuxSnapshot, PaneId, PaneInfo,
    PaneSnapshot, PaneStatus, Rect, SessionId, SessionInfo, SessionInspection, SessionSnapshot,
    SplitDirection, WindowId, WindowInfo, WindowSnapshot, layout_rects,
};
use crate::render::{
    Snapshot, SnapshotPane, capture_html, capture_text, capture_vt, encode_snapshot, pane_rows,
};
use crate::wire::{
    self, AttachAccept, CreatedPane, CreatedSession, Frame, Request, RequestEnvelope, Response,
    ResponseEnvelope, ServerStatus, WaitResult,
};
use base64::Engine as _;
use eyre::{Context as _, Result, bail, eyre};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerFile {
    pub pid: u32,
    pub endpoint: String,
    pub token: String,
    pub version: String,
    #[serde(default = "default_server_file_scrollback")]
    pub scrollback: usize,
    pub started: chrono::DateTime<chrono::Utc>,
}

fn default_server_file_scrollback() -> usize {
    crate::model::DEFAULT_SCROLLBACK
}

pub fn server_file(root: &Path) -> PathBuf {
    root.join("server.json")
}

pub fn server_log(root: &Path) -> PathBuf {
    root.join("server.log")
}

pub fn autosave_file(root: &Path) -> PathBuf {
    root.join("autosave.json")
}

pub fn read_server_file(root: &Path) -> Option<ServerFile> {
    serde_json::from_slice(&std::fs::read(server_file(root)).ok()?).ok()
}

pub async fn run_server(root: PathBuf, scrollback: usize) -> Result<()> {
    std::fs::create_dir_all(&root)
        .with_context(|| format!("could not create {}", root.display()))?;
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let endpoint = format!("tcp://{}", listener.local_addr()?);
    let file = ServerFile {
        pid: std::process::id(),
        endpoint: endpoint.clone(),
        token: Uuid::new_v4().to_string(),
        version: env!("CARGO_PKG_VERSION").into(),
        scrollback,
        started: chrono::Utc::now(),
    };
    write_server_file(&root, &file)?;
    let state = Arc::new(ServerState::new(
        endpoint,
        file.token.clone(),
        scrollback,
        file.started,
    ));
    let snapshot_state = Arc::clone(&state);
    let snapshot_shutdown = Arc::clone(&state.shutdown);
    let snapshot_root = root.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = tokio::time::sleep(std::time::Duration::from_secs(15)) => {
                    persist_mux_snapshot(&snapshot_state, &snapshot_root);
                }
                () = snapshot_shutdown.notified() => break,
            }
        }
    });
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    if let Err(error) = handle_connection(stream, state).await {
                        tracingless_eprintln(format_args!("mux client error: {error}\n"));
                    }
                });
            }
            () = state.shutdown.notified() => {
                break;
            }
        }
    }
    persist_mux_snapshot(&state, &root);
    let _ = std::fs::remove_file(server_file(&root));
    Ok(())
}

fn persist_mux_snapshot(state: &Arc<ServerState>, root: &Path) {
    let snapshot = mux_snapshot(state);
    let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) else {
        return;
    };
    let path = autosave_file(root);
    // A freshly restarted server has no live sessions yet; do not erase the
    // snapshot that `mux restore --autosave` can still recover.
    if snapshot.sessions.is_empty() && path.exists() && !state.had_sessions.load(Ordering::Relaxed)
    {
        return;
    }
    if std::fs::read(&path).is_ok_and(|existing| existing == bytes) {
        return;
    }
    let tmp = root.join("autosave.json.tmp");
    if std::fs::write(&tmp, bytes).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    let _ = std::fs::rename(tmp, path);
}

fn tracingless_eprintln(args: std::fmt::Arguments<'_>) {
    use std::io::Write as _;
    let _ = std::io::stderr().write_fmt(args);
}

fn write_server_file(root: &Path, file: &ServerFile) -> Result<()> {
    let path = server_file(root);
    let tmp = root.join("server.json.tmp");
    let bytes = serde_json::to_vec_pretty(file)?;
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub fn server_executable() -> PathBuf {
    let current = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hyperlattice"));
    if let Some(parent) = current.parent() {
        let companion = parent.join(if cfg!(windows) {
            "hyperlattice-mux-server.exe"
        } else {
            "hyperlattice-mux-server"
        });
        if companion.is_file() {
            return companion;
        }
    }
    current
}

pub fn server_executable_is_companion() -> bool {
    std::env::current_exe()
        .ok()
        .is_some_and(|current| current != server_executable())
}

pub async fn start_detached(root: &Path) -> Result<()> {
    start_detached_with_scrollback(root, None).await
}

pub async fn start_detached_with_scrollback(root: &Path, scrollback: Option<usize>) -> Result<()> {
    std::fs::create_dir_all(root)?;
    let exe = server_executable();
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(server_log(root))?;
    let err = log.try_clone()?;
    let mut command = std::process::Command::new(&exe);
    if server_executable_is_companion() {
        command.arg("--root").arg(root);
        if let Some(scrollback) = scrollback {
            command.arg("--scrollback").arg(scrollback.to_string());
        }
    } else {
        command
            .arg("mux")
            .arg("server")
            .arg("run")
            .arg("--root")
            .arg(root);
        if let Some(scrollback) = scrollback {
            command.arg("--scrollback").arg(scrollback.to_string());
        }
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(err));
    let child = command.spawn()?;
    eprintln!("started mux server pid {}", child.id());
    Ok(())
}

struct Session {
    id: SessionId,
    label: Option<String>,
    windows: Vec<Window>,
    active_window: usize,
    revision: u64,
    rows: u16,
    cols: u16,
    env: Vec<String>,
}

struct Window {
    id: WindowId,
    label: Option<String>,
    layout: Layout,
    focused: PaneId,
    zoomed: Option<PaneId>,
}

#[derive(Default)]
struct PaneCallbacks {
    replies: Vec<u8>,
    title: Option<Vec<u8>>,
    resize: Option<(u16, u16)>,
}

impl vt100::Callbacks for PaneCallbacks {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        final_char: char,
    ) {
        if first.is_none() && second.is_none() && final_char == 'n' {
            match params {
                [[5]] => self.replies.extend_from_slice(b"\x1b[0n"),
                [[6]] => {
                    let (row, column) = screen.cursor_position();
                    self.replies
                        .extend_from_slice(format!("\x1b[{};{}R", row + 1, column + 1).as_bytes());
                }
                _ => {}
            }
        }
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(title.to_vec());
    }

    fn resize(&mut self, _: &mut vt100::Screen, request: (u16, u16)) {
        self.resize = Some(request);
    }
}

struct PaneCore {
    parser: vt100::Parser<PaneCallbacks>,
    status: PaneStatus,
    rows: u16,
    cols: u16,
    output_bytes: u64,
    title: Option<String>,
}

struct PaneHandle {
    id: PaneId,
    session: SessionId,
    label: RwLock<Option<String>>,
    cwd: Option<String>,
    argv: Vec<String>,
    spawn: crate::model::SpawnSpec,
    core: Arc<Mutex<PaneCore>>,
    input: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    dirty: Arc<AtomicU64>,
}

impl PaneHandle {
    fn info(&self, window: Option<WindowId>) -> PaneInfo {
        let core = self.core.lock().unwrap();
        PaneInfo {
            id: self.id.clone(),
            session: self.session.clone(),
            window,
            label: self.label.read().unwrap().clone(),
            status: core.status.clone(),
            rows: core.rows,
            cols: core.cols,
            output_bytes: core.output_bytes,
            cwd: self.cwd.clone(),
            command: self.argv.clone(),
            title: core.title.clone(),
        }
    }

    fn write_input(&self, bytes: &[u8]) -> Result<()> {
        let input = self.input.lock().unwrap().clone();
        let Some(input) = input else {
            bail!("pane {} is closed", self.id);
        };
        input
            .send(bytes.to_vec())
            .map_err(|_| eyre!("pane {} input is closed", self.id))
    }

    fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        if rows == 0 || cols == 0 {
            return Ok(());
        }
        {
            let mut core = self.core.lock().unwrap();
            if core.rows == rows && core.cols == cols {
                return Ok(());
            }
            core.rows = rows;
            core.cols = cols;
            core.parser.screen_mut().set_size(rows, cols);
        }
        if let Some(master) = self.master.lock().unwrap().as_ref() {
            master
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|err| eyre!(err.to_string()))?;
        }
        self.dirty.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn close(&self) {
        if let Some(killer) = self.killer.lock().unwrap().as_mut() {
            let _ = killer.kill();
        }
        self.input.lock().unwrap().take();
        self.master.lock().unwrap().take();
        let mut core = self.core.lock().unwrap();
        if matches!(core.status, PaneStatus::Running) {
            core.status = PaneStatus::Closed;
        }
        self.dirty.fetch_add(1, Ordering::Relaxed);
    }
}

struct Inner {
    sessions: HashMap<SessionId, Session>,
    panes: HashMap<PaneId, Arc<PaneHandle>>,
    tombstones: HashMap<String, (String, Option<i32>)>,
}

pub struct ServerState {
    inner: RwLock<Inner>,
    had_sessions: AtomicBool,
    events: broadcast::Sender<Event>,
    shutdown: Arc<Notify>,
    endpoint: String,
    token: String,
    scrollback: usize,
    started: chrono::DateTime<chrono::Utc>,
}

impl ServerState {
    fn new(
        endpoint: String,
        token: String,
        scrollback: usize,
        started: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let (events, _) = broadcast::channel(1024);
        Self {
            inner: RwLock::new(Inner {
                sessions: HashMap::new(),
                panes: HashMap::new(),
                tombstones: HashMap::new(),
            }),
            had_sessions: AtomicBool::new(false),
            events,
            shutdown: Arc::new(Notify::new()),
            endpoint,
            token,
            scrollback,
            started,
        }
    }

    fn event_for(
        &self,
        kind: &str,
        session: Option<&SessionId>,
        window: Option<&WindowId>,
        pane: Option<&PaneId>,
        data: serde_json::Value,
    ) {
        let mut event = Event::new(kind);
        event.session = session.cloned();
        event.window = window.cloned();
        event.pane = pane.cloned();
        event.data = data;
        let _ = self.events.send(event);
    }

    fn status(&self) -> ServerStatus {
        let inner = self.inner.read().unwrap();
        ServerStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            pid: std::process::id(),
            endpoint: self.endpoint.clone(),
            sessions: inner.sessions.len(),
            panes: inner.panes.len(),
            scrollback: self.scrollback,
            started: self.started,
        }
    }
}

async fn handle_connection(stream: TcpStream, state: Arc<ServerState>) -> Result<()> {
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    let hello_frame = wire::read_frame(&mut reader)
        .await?
        .ok_or_else(|| eyre!("connection closed before hello"))?;
    if hello_frame.kind != wire::FRAME_HELLO {
        bail!("first frame was not hello");
    }
    let hello: wire::Hello = hello_frame.parse_json()?;
    if hello.token != state.token {
        bail!("bad mux server token");
    }
    if hello.protocol != crate::model::PROTOCOL_VERSION {
        bail!("unsupported mux protocol {}", hello.protocol);
    }
    let client_id = uuid::Uuid::new_v4().to_string();
    state.event_for(
        "client_connected",
        None,
        None,
        None,
        serde_json::json!({"client": client_id}),
    );
    let ok = Frame::json(
        wire::FRAME_HELLO_OK,
        &wire::HelloOk {
            protocol: crate::model::PROTOCOL_VERSION,
            server: env!("CARGO_PKG_VERSION").into(),
        },
    )?;
    wire::write_frame(&mut writer, &ok).await?;

    let (outgoing, mut outgoing_rx) = mpsc::channel::<Frame>(256);
    let writer_task = tokio::spawn(async move {
        while let Some(frame) = outgoing_rx.recv().await {
            if wire::write_frame(&mut writer, &frame).await.is_err() {
                break;
            }
        }
    });

    while let Some(frame) = wire::read_frame(&mut reader).await? {
        match frame.kind {
            wire::FRAME_REQUEST => {
                let envelope: RequestEnvelope = frame.parse_json()?;
                let state = Arc::clone(&state);
                let outgoing = outgoing.clone();
                tokio::spawn(async move {
                    let response = match handle_request(state, envelope.op, outgoing.clone()).await
                    {
                        Ok(response) => ResponseEnvelope::ok(envelope.request_id, response),
                        Err(error) => {
                            ResponseEnvelope::error(envelope.request_id, error.to_string())
                        }
                    };
                    if let Ok(frame) = Frame::json(wire::FRAME_RESPONSE, &response) {
                        let _ = outgoing.send(frame).await;
                    }
                });
            }
            wire::FRAME_INPUT => {
                if let Some((pane, bytes)) = wire::decode_input(&frame.payload) {
                    let pane_id = PaneId::from_str_lenient(&pane);
                    let handle = {
                        let inner = state.inner.read().unwrap();
                        inner.panes.get(&pane_id).cloned()
                    };
                    if let Some(handle) = handle {
                        let _ = handle.write_input(bytes);
                    }
                }
            }
            wire::FRAME_DETACH => break,
            _ => {}
        }
    }
    drop(outgoing);
    writer_task.abort();
    let _ = writer_task.await;
    state.event_for(
        "client_disconnected",
        None,
        None,
        None,
        serde_json::json!({"client": client_id}),
    );
    Ok(())
}

trait FromStrLenient {
    fn from_str_lenient(value: &str) -> Self;
}

impl FromStrLenient for PaneId {
    fn from_str_lenient(value: &str) -> Self {
        value.parse().unwrap_or_else(|_| PaneId::new())
    }
}

async fn handle_request(
    state: Arc<ServerState>,
    op: Request,
    outgoing: mpsc::Sender<Frame>,
) -> Result<Response> {
    match op {
        Request::Ping => Ok(Response::Pong),
        Request::ServerStatus => Ok(Response::ServerStatus(state.status())),
        Request::ServerStop => {
            let shutdown = &state.shutdown;
            shutdown.notify_waiters();
            Ok(Response::ServerStopped)
        }
        Request::NewSession {
            label,
            window_label,
            spawn,
        } => new_session(&state, label, window_label, spawn).map(Response::CreatedSession),
        Request::ListSessions => Ok(Response::Sessions(list_sessions(&state))),
        Request::InspectSession { target } => {
            inspect_session(&state, &target).map(Response::Session)
        }
        Request::KillSessions { targets } => {
            kill_sessions(&state, &targets)?;
            Ok(Response::Done)
        }
        Request::CreatePane {
            session,
            window,
            anchor,
            direction,
            ratio,
            new_window,
            focus,
            spawn,
        } => create_pane(
            &state, session, window, anchor, direction, ratio, new_window, focus, spawn,
        )
        .map(Response::CreatedPane),
        Request::ListWindows { session } => list_windows(&state, session).map(Response::Windows),
        Request::ListPanes { session } => list_panes(&state, session).map(Response::Panes),
        Request::InspectPane { target, session } => {
            inspect_pane(&state, &target, session).map(Response::Pane)
        }
        Request::ClosePanes { targets, session } => {
            close_panes(&state, &targets, session)?;
            Ok(Response::Done)
        }
        Request::CloseWindow { target, session } => {
            close_window(&state, &target, session)?;
            Ok(Response::Done)
        }
        Request::Input {
            pane,
            session,
            data_base64,
        } => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64)?;
            let pane = resolve_pane(&state, Some(&pane), session.as_deref())?;
            pane.write_input(&bytes)?;
            Ok(Response::Done)
        }
        Request::Capture {
            pane,
            session,
            window,
            format,
            trim,
            unwrap,
        } => capture(&state, pane, session, window, format, trim, unwrap).map(Response::Capture),
        Request::ResizePane {
            pane,
            session,
            rows,
            cols,
        } => {
            let pane = resolve_pane(&state, Some(&pane), session.as_deref())?;
            pane.resize(rows, cols)?;
            Ok(Response::Done)
        }
        Request::ResizeSplit {
            pane,
            session,
            ratio,
        } => {
            resize_split(&state, &pane, session, ratio)?;
            Ok(Response::Done)
        }
        Request::Focus { session, target } => {
            focus(&state, session, &target)?;
            Ok(Response::Done)
        }
        Request::Zoom { session, pane, on } => {
            zoom(&state, session, pane, on)?;
            Ok(Response::Done)
        }
        Request::Attach {
            session,
            rows,
            cols,
        } => {
            let accepted = attach(&state, &session, rows, cols)?;
            tokio::spawn(render_attached(
                Arc::clone(&state),
                accepted.session.clone(),
                outgoing,
            ));
            Ok(Response::Attach(accepted))
        }
        Request::AttachResize {
            session,
            rows,
            cols,
        } => {
            apply_window_size(
                &state,
                &resolve_session(&state, Some(&session))?,
                rows,
                cols,
            )?;
            Ok(Response::Done)
        }
        Request::Wait {
            target,
            session,
            timeout_ms,
        } => wait_target(state, target, session, timeout_ms)
            .await
            .map(Response::Wait),
        Request::SubscribeEvents { session, all } => {
            subscribe_events(state, session, all, outgoing);
            Ok(Response::EventsSubscribed)
        }
        Request::SessionEnvironment {
            session,
            set,
            unset,
        } => {
            let session = resolve_session(&state, session.as_deref())?;
            let mut inner = state.inner.write().unwrap();
            let session = inner
                .sessions
                .get_mut(&session)
                .ok_or_else(|| eyre!("session not found"))?;
            for name in &unset {
                if name.is_empty() || name.contains('=') {
                    bail!("invalid environment name: {name}");
                }
                session
                    .env
                    .retain(|entry| entry.split('=').next() != Some(name));
            }
            for assignment in set {
                let Some((name, _)) = assignment.split_once('=') else {
                    bail!("environment assignment must be NAME=VALUE: {assignment}");
                };
                if name.is_empty() {
                    bail!("environment name cannot be empty");
                }
                session
                    .env
                    .retain(|entry| entry.split('=').next() != Some(name));
                session.env.push(assignment);
            }
            let mut env = session.env.clone();
            env.sort();
            Ok(Response::Environment(env))
        }
        Request::Snapshot => Ok(Response::Snapshot(mux_snapshot(&state))),
        Request::Restore { snapshot } => {
            restore_mux(&state, snapshot)?;
            Ok(Response::Done)
        }
    }
}

fn spawn_process(
    state: &Arc<ServerState>,
    session: &SessionId,
    spawn: &crate::wire::SpawnRequest,
    rows: u16,
    cols: u16,
    pane_id: Option<PaneId>,
) -> Result<Arc<PaneHandle>> {
    let id = pane_id.unwrap_or_default();
    let pty = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| eyre!(err.to_string()))?;
    let mut reader = pty
        .master
        .try_clone_reader()
        .map_err(|err| eyre!(err.to_string()))?;
    let mut writer = pty
        .master
        .take_writer()
        .map_err(|err| eyre!(err.to_string()))?;
    let mut spawn = spawn.clone();
    let inherited = state
        .inner
        .read()
        .unwrap()
        .sessions
        .get(session)
        .map(|session| session.env.clone())
        .unwrap_or_default();
    if !inherited.is_empty() {
        let mut env = inherited;
        env.extend(spawn.env);
        spawn.env = env;
    }
    let mut command = build_command(&spawn.command_spec())?;
    command.env("TERM", "xterm-256color");
    command.env("HL_MUX_SESSION", session.as_str());
    command.env("HL_MUX_PANE", id.as_str());
    if let Some(cwd) = &spawn.cwd {
        command.cwd(cwd);
    }
    let mut child = pty
        .slave
        .spawn_command(command)
        .map_err(|err| eyre!(err.to_string()))?;
    drop(pty.slave);
    let killer = child.clone_killer();
    let (input, input_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        for bytes in input_rx {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let handle = Arc::new(PaneHandle {
        id: id.clone(),
        session: session.clone(),
        label: RwLock::new(spawn.label.clone()),
        cwd: spawn.cwd.clone(),
        argv: spawn.argv.clone(),
        spawn: crate::model::SpawnSpec {
            command: spawn.command_spec(),
            cwd: spawn.cwd.clone(),
            keep_open: spawn.keep_open,
            label: spawn.label.clone(),
        },
        core: Arc::new(Mutex::new(PaneCore {
            parser: vt100::Parser::new_with_callbacks(
                rows,
                cols,
                state.scrollback,
                PaneCallbacks::default(),
            ),
            status: PaneStatus::Running,
            rows,
            cols,
            output_bytes: 0,
            title: None,
        })),
        input: Mutex::new(Some(input.clone())),
        master: Mutex::new(Some(pty.master)),
        killer: Mutex::new(Some(killer)),
        dirty: Arc::new(AtomicU64::new(1)),
    });
    let read_core = Arc::clone(&handle.core);
    let read_input = input.clone();
    let read_dirty = Arc::clone(&handle.dirty);
    let pane_for_read = id.clone();
    let session_for_read = session.clone();
    let state_for_read = Arc::clone(state);
    std::thread::spawn(move || {
        let dirty = read_dirty;
        let mut bytes = vec![0_u8; 4 * 1024];
        loop {
            let count = match reader.read(&mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let (replies, title, resize) = {
                let mut core = read_core.lock().unwrap();
                core.parser.process(&bytes[..count]);
                core.output_bytes += count as u64;
                let callbacks = core.parser.callbacks_mut();
                let replies = std::mem::take(&mut callbacks.replies);
                let title = callbacks.title.take();
                let resize = callbacks.resize.take();
                if let Some(title_bytes) = &title {
                    core.title = Some(String::from_utf8_lossy(title_bytes).into_owned());
                }
                (replies, title, resize)
            };
            if !replies.is_empty() {
                let _ = read_input.send(replies);
            }
            if let Some((rows, cols)) = resize {
                let mut core = read_core.lock().unwrap();
                core.rows = rows;
                core.cols = cols;
                core.parser.screen_mut().set_size(rows, cols);
            }
            dirty.fetch_add(1, Ordering::Relaxed);
            if let Some(title) = title {
                state_for_read.event_for(
                    "pane_title_changed",
                    Some(&session_for_read),
                    None,
                    Some(&pane_for_read),
                    serde_json::json!({"title": String::from_utf8_lossy(&title)}),
                );
            }
        }
    });
    let exit_core = Arc::clone(&handle.core);
    let exit_dirty = Arc::clone(&handle.dirty);
    let exit_pane = id.clone();
    let exit_session = session.clone();
    let exit_state = Arc::clone(state);
    let keep_open = spawn.keep_open;
    std::thread::spawn(move || {
        let status = child.wait();
        let code = status.map(|status| status.exit_code() as i32).unwrap_or(1);
        {
            let mut core = exit_core.lock().unwrap();
            if matches!(core.status, PaneStatus::Running) {
                core.status = PaneStatus::Exited(code);
            }
        }
        exit_dirty.fetch_add(1, Ordering::Relaxed);
        exit_state.event_for(
            "pane_exited",
            Some(&exit_session),
            None,
            Some(&exit_pane),
            serde_json::json!({"exit_status": code}),
        );
        if !keep_open {
            close_pane_by_id(&exit_state, &exit_pane, false);
        }
    });
    Ok(handle)
}

fn shell_quote(value: &str) -> String {
    if value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'/' | b'.' | b'_' | b'-' | b'=' | b':' | b',' | b'+' | b'%' | b'@'
            )
    }) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn build_command(spec: &crate::model::CommandSpec) -> Result<CommandBuilder> {
    let shell_env = if cfg!(windows) { "COMSPEC" } else { "SHELL" };
    let fallback = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    let shell = spec
        .shell
        .clone()
        .or_else(|| std::env::var(shell_env).ok())
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| fallback.into());
    let mut command = if spec.argv.is_empty() {
        if spec.shell_none {
            bail!("--shell=none requires a command");
        }
        CommandBuilder::new(shell)
    } else if spec.shell_none {
        let program = spec.argv.first().unwrap();
        let mut command = CommandBuilder::new(program);
        command.args(&spec.argv[1..]);
        command
    } else if cfg!(windows) {
        let mut command = CommandBuilder::new(shell);
        command.arg("/C");
        command.arg(spec.argv.join(" "));
        command
    } else {
        let joined = spec
            .argv
            .iter()
            .map(|arg| shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ");
        let mut command = CommandBuilder::new(shell);
        let mode = if spec.interactive { "-ic" } else { "-lc" };
        command.arg(mode);
        command.arg(joined);
        command
    };
    for entry in &spec.env {
        if let Some((name, value)) = entry.split_once('=') {
            command.env(name, value);
        } else if let Ok(value) = std::env::var(entry) {
            command.env(entry, value);
        }
    }
    Ok(command)
}

fn new_session(
    state: &Arc<ServerState>,
    label: Option<String>,
    window_label: Option<String>,
    spawn: crate::wire::SpawnRequest,
) -> Result<CreatedSession> {
    let session_id = SessionId::new();
    let window_id = WindowId::new();
    let pane = spawn_process(state, &session_id, &spawn, DEFAULT_ROWS, DEFAULT_COLS, None)?;
    let pane_id = pane.id.clone();
    let window = Window {
        id: window_id.clone(),
        label: window_label,
        layout: Layout::Pane(pane_id.clone()),
        focused: pane_id.clone(),
        zoomed: None,
    };
    let session = Session {
        id: session_id.clone(),
        label,
        windows: vec![window],
        active_window: 0,
        revision: 1,
        rows: DEFAULT_ROWS,
        cols: DEFAULT_COLS,
        env: Vec::new(),
    };
    {
        let mut inner = state.inner.write().unwrap();
        inner.panes.insert(pane_id.clone(), pane);
        inner.sessions.insert(session_id.clone(), session);
    }
    state.had_sessions.store(true, Ordering::Relaxed);
    state.event_for(
        "session_created",
        Some(&session_id),
        None,
        None,
        serde_json::Value::Null,
    );
    state.event_for(
        "pane_created",
        Some(&session_id),
        Some(&window_id),
        Some(&pane_id),
        serde_json::Value::Null,
    );
    Ok(CreatedSession {
        session_id,
        window_id,
        pane_ids: vec![pane_id],
    })
}

fn list_sessions(state: &Arc<ServerState>) -> Vec<SessionInfo> {
    let inner = state.inner.read().unwrap();
    inner
        .sessions
        .values()
        .map(|session| SessionInfo {
            id: session.id.clone(),
            label: session.label.clone(),
            windows: session.windows.len(),
            panes: session
                .windows
                .iter()
                .map(|window| window.layout.pane_ids().len())
                .sum(),
        })
        .collect()
}

fn mux_snapshot(state: &Arc<ServerState>) -> MuxSnapshot {
    let inner = state.inner.read().unwrap();
    let mut sessions: Vec<_> = inner.sessions.values().collect();
    sessions.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
    MuxSnapshot {
        version: 1,
        created_at: chrono::Utc::now(),
        sessions: sessions
            .into_iter()
            .map(|session| SessionSnapshot {
                id: session.id.clone(),
                label: session.label.clone(),
                rows: session.rows,
                cols: session.cols,
                active_window: session.active_window,
                env: session.env.clone(),
                windows: session
                    .windows
                    .iter()
                    .map(|window| WindowSnapshot {
                        id: window.id.clone(),
                        label: window.label.clone(),
                        layout: window.layout.clone(),
                        focused: window.focused.clone(),
                        zoomed: window.zoomed.clone(),
                        panes: window
                            .layout
                            .pane_ids()
                            .into_iter()
                            .filter_map(|pane_id| {
                                inner.panes.get(&pane_id).map(|pane| {
                                    let core = pane.core.lock().unwrap();
                                    PaneSnapshot {
                                        id: pane.id.clone(),
                                        spawn: pane.spawn.clone(),
                                        rows: core.rows,
                                        cols: core.cols,
                                    }
                                })
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn spawn_request_from_spec(spec: &crate::model::SpawnSpec) -> wire::SpawnRequest {
    wire::SpawnRequest {
        argv: spec.command.argv.clone(),
        cwd: spec.cwd.clone(),
        keep_open: spec.keep_open,
        shell: spec.command.shell.clone(),
        shell_none: spec.command.shell_none,
        interactive: spec.command.interactive,
        env: spec.command.env.clone(),
        label: spec.label.clone(),
    }
}

fn restore_mux(state: &Arc<ServerState>, snapshot: MuxSnapshot) -> Result<()> {
    if snapshot.version != 1 {
        bail!("unsupported mux snapshot version: {}", snapshot.version);
    }
    let mut pane_ids = HashSet::new();
    let mut session_ids = HashSet::new();
    {
        let inner = state.inner.read().unwrap();
        for session in &snapshot.sessions {
            if !session_ids.insert(session.id.clone()) {
                bail!("snapshot session is duplicated: {}", session.id.as_str());
            }
            if inner.sessions.contains_key(&session.id) {
                bail!("session already exists: {}", session.id.as_str());
            }
            if session.windows.is_empty() {
                bail!("snapshot session {} has no windows", session.id.as_str());
            }
            if session.active_window >= session.windows.len() {
                bail!(
                    "snapshot session {} has an invalid active window",
                    session.id.as_str()
                );
            }
            let mut window_ids = HashSet::new();
            for window in &session.windows {
                if !window_ids.insert(window.id.clone()) {
                    bail!("snapshot window is duplicated: {}", window.id.as_str());
                }
                let layout_ids: HashSet<_> = window.layout.pane_ids().into_iter().collect();
                let snapshot_ids: HashSet<_> =
                    window.panes.iter().map(|pane| pane.id.clone()).collect();
                if layout_ids != snapshot_ids {
                    bail!(
                        "snapshot window {} has mismatched pane records",
                        window.id.as_str()
                    );
                }
                if !layout_ids.contains(&window.focused) {
                    bail!(
                        "snapshot window {} has an invalid focused pane",
                        window.id.as_str()
                    );
                }
                if window
                    .zoomed
                    .as_ref()
                    .is_some_and(|pane| !layout_ids.contains(pane))
                {
                    bail!(
                        "snapshot window {} has an invalid zoomed pane",
                        window.id.as_str()
                    );
                }
                for pane in &window.panes {
                    if !pane_ids.insert(pane.id.clone()) || inner.panes.contains_key(&pane.id) {
                        bail!(
                            "snapshot pane is duplicated or already exists: {}",
                            pane.id.as_str()
                        );
                    }
                }
            }
        }
    }

    struct PreparedSession {
        id: SessionId,
        label: Option<String>,
        windows: Vec<Window>,
        active_window: usize,
        revision: u64,
        rows: u16,
        cols: u16,
        env: Vec<String>,
        panes: Vec<Arc<PaneHandle>>,
    }

    let mut prepared_sessions = Vec::new();
    for session_snapshot in &snapshot.sessions {
        let session_id = session_snapshot.id.clone();
        let mut spawned = Vec::new();
        for window in &session_snapshot.windows {
            for pane in &window.panes {
                let request = spawn_request_from_spec(&pane.spawn);
                match spawn_process(
                    state,
                    &session_id,
                    &request,
                    pane.rows.max(1),
                    pane.cols.max(1),
                    Some(pane.id.clone()),
                ) {
                    Ok(handle) => spawned.push(handle),
                    Err(error) => {
                        for handle in prepared_sessions
                            .iter()
                            .flat_map(|prepared: &PreparedSession| prepared.panes.iter())
                            .chain(spawned.iter())
                        {
                            handle.close();
                        }
                        return Err(error).with_context(|| {
                            format!("could not restore pane {}", pane.id.as_str())
                        });
                    }
                }
            }
        }
        let windows: Vec<_> = session_snapshot
            .windows
            .iter()
            .map(|window| Window {
                id: window.id.clone(),
                label: window.label.clone(),
                layout: window.layout.clone(),
                focused: window.focused.clone(),
                zoomed: window.zoomed.clone(),
            })
            .collect();
        prepared_sessions.push(PreparedSession {
            id: session_id,
            label: session_snapshot.label.clone(),
            windows,
            active_window: session_snapshot.active_window,
            revision: 1,
            rows: session_snapshot.rows.max(1),
            cols: session_snapshot.cols.max(1),
            env: session_snapshot.env.clone(),
            panes: spawned,
        });
    }

    {
        let mut inner = state.inner.write().unwrap();
        for prepared in &prepared_sessions {
            if inner.sessions.contains_key(&prepared.id) {
                for handle in prepared_sessions
                    .iter()
                    .flat_map(|prepared| prepared.panes.iter())
                {
                    handle.close();
                }
                bail!("session already exists: {}", prepared.id.as_str());
            }
        }
        for prepared in prepared_sessions {
            for handle in prepared.panes {
                inner.panes.insert(handle.id.clone(), handle);
            }
            state.had_sessions.store(true, Ordering::Relaxed);
            inner.sessions.insert(
                prepared.id.clone(),
                Session {
                    id: prepared.id.clone(),
                    label: prepared.label,
                    windows: prepared.windows,
                    active_window: prepared.active_window,
                    revision: prepared.revision,
                    rows: prepared.rows,
                    cols: prepared.cols,
                    env: prepared.env,
                },
            );
        }
    }
    for session_snapshot in &snapshot.sessions {
        for window in &session_snapshot.windows {
            resize_window_panes(state, &session_snapshot.id, &window.id);
        }
        state.event_for(
            "session_created",
            Some(&session_snapshot.id),
            None,
            None,
            serde_json::json!({"restored": true}),
        );
    }
    Ok(())
}

fn matches_id(id: &str, target: &str) -> bool {
    id == target
        || id.ends_with(target)
        || id
            .split_once(':')
            .is_some_and(|(_, suffix)| suffix.replace('-', "").starts_with(target))
}

fn resolve_session(state: &Arc<ServerState>, target: Option<&str>) -> Result<SessionId> {
    let inner = state.inner.read().unwrap();
    if let Some(target) = target {
        let matches: Vec<_> = inner
            .sessions
            .values()
            .filter(|session| {
                session.id.as_str() == target
                    || session.label.as_deref() == Some(target)
                    || matches_id(session.id.as_str(), target)
            })
            .collect();
        return match matches.len() {
            0 => Err(eyre!("session not found: {target}")),
            1 => Ok(matches[0].id.clone()),
            _ => Err(eyre!("session target is ambiguous: {target}")),
        };
    }
    if inner.sessions.len() == 1 {
        return Ok(inner.sessions.values().next().unwrap().id.clone());
    }
    Err(eyre!("no session selected"))
}

fn resolve_window_in(session: &Session, target: Option<&str>) -> Result<usize> {
    if session.windows.is_empty() {
        bail!("session has no windows");
    }
    let Some(target) = target else {
        return Ok(session.active_window.min(session.windows.len() - 1));
    };
    if let Ok(index) = target.parse::<usize>()
        && (1..=session.windows.len()).contains(&index)
    {
        return Ok(index - 1);
    }
    let matches: Vec<_> = session
        .windows
        .iter()
        .enumerate()
        .filter(|(_, window)| {
            window.id.as_str() == target
                || window.label.as_deref() == Some(target)
                || matches_id(window.id.as_str(), target)
        })
        .collect();
    match matches.len() {
        0 => Err(eyre!("window not found: {target}")),
        1 => Ok(matches[0].0),
        _ => Err(eyre!("window target is ambiguous: {target}")),
    }
}

fn resolve_pane(
    state: &Arc<ServerState>,
    target: Option<&str>,
    session_target: Option<&str>,
) -> Result<Arc<PaneHandle>> {
    let session_filter = session_target
        .map(|target| resolve_session(state, Some(target)))
        .transpose()?;
    if target.is_none() {
        let session_id = match session_filter {
            Some(session) => session,
            None => resolve_session(state, None)?,
        };
        let inner = state.inner.read().unwrap();
        let session = inner
            .sessions
            .get(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let window = session
            .windows
            .get(session.active_window)
            .ok_or_else(|| eyre!("session has no active window"))?;
        return inner
            .panes
            .get(&window.focused)
            .cloned()
            .ok_or_else(|| eyre!("focused pane not found"));
    }
    let target = target.unwrap();
    let inner = state.inner.read().unwrap();
    let matches: Vec<_> = inner
        .panes
        .values()
        .filter(|pane| {
            if let Some(session) = session_filter.as_ref()
                && pane.session != *session
            {
                return false;
            }
            pane.id.as_str() == target
                || pane.label.read().unwrap().as_deref() == Some(target)
                || matches_id(pane.id.as_str(), target)
        })
        .cloned()
        .collect();
    match matches.len() {
        0 => Err(eyre!("pane not found: {target}")),
        1 => Ok(matches[0].clone()),
        _ => Err(eyre!("pane target is ambiguous: {target}")),
    }
}

fn inspect_session(state: &Arc<ServerState>, target: &str) -> Result<SessionInspection> {
    let id = resolve_session(state, Some(target))?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&id)
        .ok_or_else(|| eyre!("session not found: {target}"))?;
    let windows: Vec<_> = session
        .windows
        .iter()
        .enumerate()
        .map(|(index, window)| WindowInfo {
            id: window.id.clone(),
            label: window.label.clone(),
            active: index == session.active_window,
            focused_pane: Some(window.focused.clone()),
            panes: window.layout.pane_ids(),
        })
        .collect();
    let mut panes = Vec::new();
    for window in &session.windows {
        for pane in window.layout.pane_ids() {
            if let Some(handle) = inner.panes.get(&pane) {
                panes.push(handle.info(Some(window.id.clone())));
            }
        }
    }
    Ok(SessionInspection {
        session: SessionInfo {
            id: session.id.clone(),
            label: session.label.clone(),
            windows: session.windows.len(),
            panes: windows.iter().map(|window| window.panes.len()).sum(),
        },
        active_window: session
            .windows
            .get(session.active_window)
            .map(|window| window.id.clone()),
        windows,
        panes,
    })
}

fn kill_sessions(state: &Arc<ServerState>, targets: &[String]) -> Result<()> {
    let ids: Vec<_> = targets
        .iter()
        .map(|target| resolve_session(state, Some(target)))
        .collect::<Result<_>>()?;
    for id in ids {
        let panes = {
            let inner = state.inner.read().unwrap();
            inner
                .sessions
                .get(&id)
                .map(|session| {
                    session
                        .windows
                        .iter()
                        .flat_map(|window| window.layout.pane_ids())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        for pane in panes {
            close_pane_by_id(state, &pane, true);
        }
        let removed = {
            let mut inner = state.inner.write().unwrap();
            inner.sessions.remove(&id)
        };
        if removed.is_some() {
            state.event_for(
                "session_destroyed",
                Some(&id),
                None,
                None,
                serde_json::Value::Null,
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn create_pane(
    state: &Arc<ServerState>,
    session_target: Option<String>,
    window_target: Option<String>,
    anchor_target: Option<String>,
    direction: Option<SplitDirection>,
    ratio: u8,
    new_window: bool,
    focus: bool,
    spawn: crate::wire::SpawnRequest,
) -> Result<CreatedPane> {
    if !(1..=99).contains(&ratio) {
        bail!("--ratio must be between 1 and 99");
    }
    let session_id = resolve_session(state, session_target.as_deref())?;
    let pane = spawn_process(state, &session_id, &spawn, DEFAULT_ROWS, DEFAULT_COLS, None)?;
    let pane_id = pane.id.clone();
    let (window_id, revision) = {
        let mut inner = state.inner.write().unwrap();
        let session = inner
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let window_id = if new_window || session.windows.is_empty() {
            let window_id = WindowId::new();
            session.windows.push(Window {
                id: window_id.clone(),
                label: spawn.label.clone(),
                layout: Layout::Pane(pane_id.clone()),
                focused: pane_id.clone(),
                zoomed: None,
            });
            if focus {
                session.active_window = session.windows.len() - 1;
            }
            window_id
        } else {
            let window_index = if window_target.is_none() && anchor_target.is_some() {
                let anchor = PaneId::from_str_lenient(anchor_target.as_deref().unwrap());
                session
                    .windows
                    .iter()
                    .position(|window| window.layout.contains(&anchor))
                    .ok_or_else(|| eyre!("split anchor is not in the session"))?
            } else {
                resolve_window_in(session, window_target.as_deref())?
            };
            let window = &mut session.windows[window_index];
            let anchor = if let Some(anchor) = anchor_target.as_deref() {
                PaneId::from_str_lenient(anchor)
            } else {
                window.focused.clone()
            };
            let direction = direction.unwrap_or(SplitDirection::Right);
            if !window
                .layout
                .split(&anchor, pane_id.clone(), direction, ratio)
            {
                bail!("split anchor is not in the selected window");
            }
            if focus {
                window.focused = pane_id.clone();
                session.active_window = window_index;
            }
            window.id.clone()
        };
        session.revision += 1;
        let revision = session.revision;
        inner.panes.insert(pane_id.clone(), pane);
        (window_id, revision)
    };
    resize_window_panes(state, &session_id, &window_id);
    state.event_for(
        "pane_created",
        Some(&session_id),
        Some(&window_id),
        Some(&pane_id),
        serde_json::Value::Null,
    );
    Ok(CreatedPane {
        session_id,
        window_id,
        pane_ids: vec![pane_id],
        revision,
    })
}

fn list_windows(
    state: &Arc<ServerState>,
    session_target: Option<String>,
) -> Result<Vec<WindowInfo>> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    Ok(session
        .windows
        .iter()
        .enumerate()
        .map(|(index, window)| WindowInfo {
            id: window.id.clone(),
            label: window.label.clone(),
            active: index == session.active_window,
            focused_pane: Some(window.focused.clone()),
            panes: window.layout.pane_ids(),
        })
        .collect())
}

fn list_panes(state: &Arc<ServerState>, session_target: Option<String>) -> Result<Vec<PaneInfo>> {
    let inner = state.inner.read().unwrap();
    let session_id = if session_target.is_some() || inner.sessions.len() == 1 {
        Some(resolve_session(state, session_target.as_deref())?)
    } else {
        None
    };
    let mut out = Vec::new();
    for pane in inner.panes.values() {
        if session_id.as_ref().is_some_and(|id| pane.session != *id) {
            continue;
        }
        let window = inner
            .sessions
            .get(&pane.session)
            .and_then(|session| {
                session
                    .windows
                    .iter()
                    .find(|window| window.layout.contains(&pane.id))
            })
            .map(|window| window.id.clone());
        out.push(pane.info(window));
    }
    out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    Ok(out)
}

fn inspect_pane(
    state: &Arc<ServerState>,
    target: &str,
    session: Option<String>,
) -> Result<PaneInfo> {
    let pane = resolve_pane(state, Some(target), session.as_deref())?;
    let inner = state.inner.read().unwrap();
    let window = inner
        .sessions
        .get(&pane.session)
        .and_then(|session| {
            session
                .windows
                .iter()
                .find(|window| window.layout.contains(&pane.id))
        })
        .map(|window| window.id.clone());
    Ok(pane.info(window))
}

fn close_panes(
    state: &Arc<ServerState>,
    targets: &[String],
    session: Option<String>,
) -> Result<()> {
    let panes: Vec<_> = targets
        .iter()
        .map(|target| {
            resolve_pane(state, Some(target), session.as_deref()).map(|pane| pane.id.clone())
        })
        .collect::<Result<_>>()?;
    for pane in panes {
        close_pane_by_id(state, &pane, true);
    }
    Ok(())
}

fn close_window(
    state: &Arc<ServerState>,
    target: &str,
    session_target: Option<String>,
) -> Result<()> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let panes = {
        let inner = state.inner.read().unwrap();
        let session = inner
            .sessions
            .get(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let index = resolve_window_in(session, Some(target))?;
        session.windows[index].layout.pane_ids()
    };
    for pane in panes {
        close_pane_by_id(state, &pane, true);
    }
    Ok(())
}

fn close_pane_by_id(state: &Arc<ServerState>, pane_id: &PaneId, explicit: bool) {
    let handle = {
        let inner = state.inner.read().unwrap();
        inner.panes.get(pane_id).cloned()
    };
    let Some(handle) = handle else { return };
    let (session_id, window_id) = {
        let mut inner = state.inner.write().unwrap();
        let session_id = handle.session.clone();
        let mut window_id = None;
        let mut close_session = false;
        if let Some(session) = inner.sessions.get_mut(&session_id) {
            let mut remove_window = None;
            for (window_index, window) in session.windows.iter_mut().enumerate() {
                if window.layout.contains(pane_id) {
                    window_id = Some(window.id.clone());
                    let was_root = matches!(&window.layout, Layout::Pane(id) if id == pane_id);
                    if was_root {
                        remove_window = Some(window_index);
                    } else {
                        window.layout.remove(pane_id);
                        if window.focused == *pane_id {
                            window.focused = window.layout.first_pane().unwrap();
                        }
                        if window.zoomed.as_ref() == Some(pane_id) {
                            window.zoomed = None;
                        }
                    }
                    break;
                }
            }
            if let Some(index) = remove_window {
                let window = session.windows.remove(index);
                window_id = Some(window.id.clone());
                if session.active_window >= session.windows.len() {
                    session.active_window = session.windows.len().saturating_sub(1);
                }
            }
            session.revision += 1;
            close_session = session.windows.is_empty();
            if close_session {
                inner.sessions.remove(&session_id);
            }
        }
        let removed = inner.panes.remove(pane_id);
        if let Some(removed) = removed {
            let status = removed.core.lock().unwrap().status.clone();
            let code = match status {
                PaneStatus::Exited(code) => Some(code),
                _ => None,
            };
            inner
                .tombstones
                .insert(pane_id.as_str().to_owned(), ("pane".into(), code));
            if inner.tombstones.len() > 1024 {
                let keys: Vec<_> = inner.tombstones.keys().take(256).cloned().collect();
                for key in keys {
                    inner.tombstones.remove(&key);
                }
            }
        }
        if close_session {
            state.event_for(
                "session_destroyed",
                Some(&session_id),
                None,
                None,
                serde_json::Value::Null,
            );
        }
        (session_id, window_id)
    };
    if let Some(window_id) = window_id.as_ref() {
        resize_window_panes(state, &session_id, window_id);
    }
    handle.close();
    state.event_for(
        if explicit {
            "pane_closed"
        } else {
            "pane_exited"
        },
        Some(&session_id),
        window_id.as_ref(),
        Some(pane_id),
        serde_json::Value::Null,
    );
}

fn capture(
    state: &Arc<ServerState>,
    pane: Option<String>,
    session: Option<String>,
    _window: Option<String>,
    format: CaptureFormat,
    trim: bool,
    unwrap: bool,
) -> Result<wire::CaptureResult> {
    let pane = resolve_pane(state, pane.as_deref(), session.as_deref())?;
    let core = pane.core.lock().unwrap();
    let bytes = match format {
        CaptureFormat::Text => capture_text(core.parser.screen(), trim, unwrap).into_bytes(),
        CaptureFormat::Vt => capture_vt(core.parser.screen(), trim, unwrap),
        CaptureFormat::Html => capture_html(core.parser.screen(), trim, unwrap).into_bytes(),
    };
    Ok(wire::CaptureResult {
        pane: pane.id.clone(),
        bytes_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        status: core.status.clone(),
    })
}

fn resize_split(
    state: &Arc<ServerState>,
    target: &str,
    session_target: Option<String>,
    ratio: u8,
) -> Result<()> {
    let pane = resolve_pane(state, Some(target), session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let session = inner
        .sessions
        .get_mut(&pane.session)
        .ok_or_else(|| eyre!("session not found"))?;
    let mut resized_window = None;
    for window in &mut session.windows {
        if window.layout.resize_ratio(&pane.id, ratio) {
            session.revision += 1;
            resized_window = Some(window.id.clone());
            break;
        }
    }
    let Some(window_id) = resized_window else {
        bail!("pane is not in a split");
    };
    drop(inner);
    resize_window_panes(state, &pane.session, &window_id);
    Ok(())
}

fn focus(state: &Arc<ServerState>, session_target: Option<String>, target: &str) -> Result<()> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let session = inner
        .sessions
        .get_mut(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    if target == "next" || target == "prev" {
        if session.windows.is_empty() {
            bail!("session has no windows");
        }
        let window = &mut session.windows[session.active_window];
        let panes = window.layout.pane_ids();
        if panes.len() > 1 {
            let index = panes
                .iter()
                .position(|pane| *pane == window.focused)
                .unwrap_or(0);
            let next = if target == "next" {
                (index + 1) % panes.len()
            } else {
                (index + panes.len() - 1) % panes.len()
            };
            window.focused = panes[next].clone();
            session.revision += 1;
        }
        return Ok(());
    }
    if let Ok(index) = target.parse::<usize>()
        && (1..=session.windows.len()).contains(&index)
    {
        session.active_window = index - 1;
        session.revision += 1;
        return Ok(());
    }
    for (window_index, window) in session.windows.iter().enumerate() {
        if window.id.as_str() == target
            || window.label.as_deref() == Some(target)
            || matches_id(window.id.as_str(), target)
        {
            session.active_window = window_index;
            session.revision += 1;
            return Ok(());
        }
        let panes = window.layout.pane_ids();
        if let Some(pane) = panes.iter().find(|pane| matches_id(pane.as_str(), target)) {
            session.active_window = window_index;
            session.windows[window_index].focused = pane.clone();
            session.revision += 1;
            return Ok(());
        }
    }
    drop(inner);
    let pane = resolve_pane(state, Some(target), session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let session = inner.sessions.get_mut(&pane.session).unwrap();
    for (window_index, window) in session.windows.iter().enumerate() {
        if window.layout.contains(&pane.id) {
            session.active_window = window_index;
            session.windows[window_index].focused = pane.id.clone();
            session.revision += 1;
            return Ok(());
        }
    }
    bail!("pane is not placed in a window")
}

fn zoom(
    state: &Arc<ServerState>,
    session_target: Option<String>,
    pane_target: Option<String>,
    on: Option<bool>,
) -> Result<()> {
    let pane = resolve_pane(state, pane_target.as_deref(), session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let session = inner
        .sessions
        .get_mut(&pane.session)
        .ok_or_else(|| eyre!("session not found"))?;
    for window in &mut session.windows {
        if window.layout.contains(&pane.id) {
            window.zoomed = match on {
                Some(true) => Some(pane.id.clone()),
                Some(false) => None,
                None => {
                    if window.zoomed.as_ref() == Some(&pane.id) {
                        None
                    } else {
                        Some(pane.id.clone())
                    }
                }
            };
            session.revision += 1;
            return Ok(());
        }
    }
    bail!("pane is not placed in a window")
}

fn resize_window_panes(state: &Arc<ServerState>, session_id: &SessionId, window_id: &WindowId) {
    let sizes = {
        let inner = state.inner.read().unwrap();
        let Some(session) = inner.sessions.get(session_id) else {
            return;
        };
        let Some(window) = session
            .windows
            .iter()
            .find(|window| window.id == *window_id)
        else {
            return;
        };
        let area = Rect {
            x: 0,
            y: 0,
            cols: session.cols,
            rows: session.rows,
        };
        layout_rects(&window.layout, area)
            .into_iter()
            .map(|(pane, rect)| (pane, rect.rows.max(1), rect.cols.max(1)))
            .collect::<Vec<_>>()
    };
    for (pane, rows, cols) in sizes {
        let handle = state.inner.read().unwrap().panes.get(&pane).cloned();
        if let Some(handle) = handle {
            let _ = handle.resize(rows, cols);
        }
    }
}

fn attach(state: &Arc<ServerState>, target: &str, rows: u16, cols: u16) -> Result<AttachAccept> {
    let session_id = resolve_session(state, Some(target))?;
    apply_window_size(state, &session_id, rows, cols)?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    Ok(AttachAccept {
        session: session_id,
        window: session
            .windows
            .get(session.active_window)
            .map(|window| window.id.clone()),
        revision: session.revision,
    })
}

fn apply_window_size(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    rows: u16,
    cols: u16,
) -> Result<()> {
    let panes = {
        let inner = state.inner.read().unwrap();
        let Some(session) = inner.sessions.get(session_id) else {
            bail!("session not found");
        };
        let area = Rect {
            x: 0,
            y: 0,
            cols,
            rows,
        };
        let mut sizes = HashMap::new();
        for window in &session.windows {
            for (pane, rect) in layout_rects(&window.layout, area) {
                sizes.insert(pane, (rect.rows.max(1), rect.cols.max(1)));
            }
        }
        sizes
    };
    for (pane, (rows, cols)) in panes {
        let handle = {
            let inner = state.inner.read().unwrap();
            inner.panes.get(&pane).cloned()
        };
        if let Some(handle) = handle {
            handle.resize(rows, cols)?;
        }
    }
    if let Some(session) = state.inner.write().unwrap().sessions.get_mut(session_id) {
        session.rows = rows;
        session.cols = cols;
        session.revision += 1;
    }
    Ok(())
}

async fn wait_target(
    state: Arc<ServerState>,
    target: String,
    session_target: Option<String>,
    timeout_ms: Option<u64>,
) -> Result<WaitResult> {
    let mut events = state.events.subscribe();
    let initial = target_state(&state, &target, session_target.as_deref());
    let Some((kind, status, done, canonical_target)) = initial else {
        bail!("wait target not found: {target}");
    };
    if done {
        return Ok(WaitResult {
            target,
            kind,
            exit_status: status,
            timed_out: false,
        });
    }
    let wait_target_name = canonical_target;
    let wait_kind = kind.clone();
    let wait = async {
        loop {
            match events.recv().await {
                Ok(event) => {
                    let matches = match wait_kind.as_str() {
                        "pane" => event
                            .pane
                            .as_ref()
                            .is_some_and(|id| matches_id(id.as_str(), &wait_target_name)),
                        "window" => event
                            .window
                            .as_ref()
                            .is_some_and(|id| matches_id(id.as_str(), &wait_target_name)),
                        _ => event
                            .session
                            .as_ref()
                            .is_some_and(|id| matches_id(id.as_str(), &wait_target_name)),
                    };
                    if matches
                        && matches!(
                            event.kind.as_str(),
                            "pane_exited" | "pane_closed" | "window_closed" | "session_destroyed"
                        )
                    {
                        let exit_status = event
                            .data
                            .get("exit_status")
                            .and_then(serde_json::Value::as_i64)
                            .map(|code| code as i32)
                            .or(status);
                        return Ok(WaitResult {
                            target: wait_target_name.clone(),
                            kind: wait_kind.clone(),
                            exit_status,
                            timed_out: false,
                        });
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    return Err(eyre!("server event stream closed"));
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
            }
        }
    };
    if let Some(timeout_ms) = timeout_ms {
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), wait).await {
            Ok(result) => result,
            Err(_) => Ok(WaitResult {
                target,
                kind,
                exit_status: None,
                timed_out: true,
            }),
        }
    } else {
        wait.await
    }
}

fn target_state(
    state: &Arc<ServerState>,
    target: &str,
    session_target: Option<&str>,
) -> Option<(String, Option<i32>, bool, String)> {
    let session_filter =
        session_target.and_then(|target| resolve_session(state, Some(target)).ok());
    let inner = state.inner.read().unwrap();
    for pane in inner.panes.values() {
        if pane.id.as_str() == target
            || matches_id(pane.id.as_str(), target)
            || pane.label.read().unwrap().as_deref() == Some(target)
        {
            if let Some(session) = session_filter.as_ref()
                && pane.session != *session
            {
                continue;
            }
            let status = pane.core.lock().unwrap().status.clone();
            return Some((
                "pane".into(),
                match status {
                    PaneStatus::Exited(code) => Some(code),
                    _ => None,
                },
                !matches!(status, PaneStatus::Running),
                pane.id.as_str().to_owned(),
            ));
        }
    }
    for (id, (kind, status)) in &inner.tombstones {
        if matches_id(id, target) {
            return Some((kind.clone(), *status, true, id.clone()));
        }
    }
    for session in inner.sessions.values() {
        if session.id.as_str() == target
            || session.label.as_deref() == Some(target)
            || matches_id(session.id.as_str(), target)
        {
            return Some((
                "session".into(),
                None,
                false,
                session.id.as_str().to_owned(),
            ));
        }
        for window in &session.windows {
            if window.id.as_str() == target
                || window.label.as_deref() == Some(target)
                || matches_id(window.id.as_str(), target)
            {
                return Some(("window".into(), None, false, window.id.as_str().to_owned()));
            }
        }
    }
    None
}

fn subscribe_events(
    state: Arc<ServerState>,
    session: Option<String>,
    all: bool,
    outgoing: mpsc::Sender<Frame>,
) {
    let session_filter = session.and_then(|target| resolve_session(&state, Some(&target)).ok());
    let mut events = state.events.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if !all && event.kind.starts_with("client_") {
                        continue;
                    }
                    if session_filter
                        .as_ref()
                        .is_some_and(|session| event.session.as_ref() != Some(session))
                    {
                        continue;
                    }
                    let Ok(frame) = wire::encode_event(&event) else {
                        continue;
                    };
                    if outgoing.try_send(frame).is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
            }
        }
    });
}

pub async fn render_attached(
    state: Arc<ServerState>,
    session_id: SessionId,
    outgoing: mpsc::Sender<Frame>,
) {
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(16));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last = None;
    loop {
        if outgoing.is_closed() {
            break;
        }
        interval.tick().await;
        let snapshot = build_snapshot(&state, &session_id);
        match snapshot {
            Some((version, snapshot)) => {
                if last == Some(version) {
                    continue;
                }
                last = Some(version);
                let frame = Frame {
                    kind: wire::FRAME_SNAPSHOT,
                    payload: encode_snapshot(&snapshot),
                };
                if outgoing.try_send(frame).is_err() {
                    tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                }
            }
            None => break,
        }
    }
}

fn build_snapshot(state: &Arc<ServerState>, session_id: &SessionId) -> Option<(u64, Snapshot)> {
    let (revision, session_label, window_label, layout, focused, zoomed, area) = {
        let inner = state.inner.read().unwrap();
        let session = inner.sessions.get(session_id)?;
        let window = session.windows.get(session.active_window)?;
        (
            session.revision,
            session
                .label
                .clone()
                .unwrap_or_else(|| session.id.short().to_owned()),
            window
                .label
                .clone()
                .unwrap_or_else(|| window.id.short().to_owned()),
            window.layout.clone(),
            window.focused.clone(),
            window.zoomed.clone(),
            Rect {
                x: 0,
                y: 0,
                cols: session.cols,
                rows: session.rows,
            },
        )
    };
    let rects = layout_rects(&layout, area);
    let mut panes = Vec::new();
    let mut dirty_version = revision;
    for (pane_id, mut rect) in rects {
        let handle = {
            let inner = state.inner.read().unwrap();
            inner.panes.get(&pane_id).cloned()
        }?;
        dirty_version = dirty_version.wrapping_add(handle.dirty.load(Ordering::Relaxed));
        if zoomed.as_ref().is_some_and(|zoomed| *zoomed != pane_id) {
            rect = Rect::default();
        } else if zoomed.as_ref() == Some(&pane_id) {
            rect = Rect {
                x: 0,
                y: 0,
                cols: area.cols,
                rows: area.rows,
            };
        }
        let core = handle.core.lock().unwrap();
        let rows = pane_rows(core.parser.screen(), core.cols, core.rows);
        let (cursor_row, cursor_col) = core.parser.screen().cursor_position();
        panes.push(SnapshotPane {
            id: pane_id.clone(),
            rect,
            focused: focused == pane_id,
            status: core.status.clone(),
            cursor_row,
            cursor_col,
            cursor_visible: !core.parser.screen().hide_cursor(),
            rows,
        });
    }
    Some((
        dirty_version,
        Snapshot {
            revision,
            cols: area.cols,
            rows: area.rows,
            session_label,
            window_label,
            panes,
        },
    ))
}

pub async fn connect_stream(endpoint: &str) -> Result<TcpStream> {
    let address = endpoint
        .strip_prefix("tcp://")
        .unwrap_or(endpoint)
        .parse::<SocketAddr>()?;
    Ok(TcpStream::connect(address).await?)
}

use crate::model::{
    CaptureFormat, DEFAULT_COLS, DEFAULT_ROWS, Event, Layout, PaneId, PaneInfo, PaneStatus, Rect,
    SessionId, SessionInfo, SessionInspection, SplitDirection, WindowId, WindowInfo, layout_rects,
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
use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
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
    pub started: chrono::DateTime<chrono::Utc>,
}

pub fn server_file(root: &Path) -> PathBuf {
    root.join("server.json")
}

pub fn server_log(root: &Path) -> PathBuf {
    root.join("server.log")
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
        started: chrono::Utc::now(),
    };
    write_server_file(&root, &file)?;
    let state = Arc::new(ServerState::new(
        endpoint,
        file.token.clone(),
        scrollback,
        file.started,
    ));
    let shutdown = Arc::clone(&state.shutdown);
    let accept_state = Arc::clone(&state);
    tokio::spawn(async move {
        shutdown.notified().await;
        let _ = std::fs::remove_file(server_file(&root));
        drop(accept_state);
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
    Ok(())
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
    } else {
        command
            .arg("mux")
            .arg("server")
            .arg("run")
            .arg("--root")
            .arg(root);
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
}

struct Window {
    id: WindowId,
    label: Option<String>,
    layout: Layout,
    focused: PaneId,
    zoomed: Option<PaneId>,
}

const TITLE_SLOTS: usize = 10;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum TitlePart {
    #[default]
    Missing,
    Unset,
    Value(Vec<u8>),
}

impl TitlePart {
    fn current(value: &Option<Vec<u8>>) -> Self {
        value
            .as_ref()
            .map_or(Self::Unset, |value| Self::Value(value.clone()))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SavedTitle {
    icon: TitlePart,
    window: TitlePart,
}

#[derive(Debug)]
struct TitleStack {
    entries: [SavedTitle; TITLE_SLOTS],
    used: usize,
}

impl Default for TitleStack {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| SavedTitle::default()),
            used: 0,
        }
    }
}

impl TitleStack {
    fn save(&mut self, position: u16, item: SavedTitle) {
        let index = if position == 0 {
            let index = self.used % TITLE_SLOTS;
            self.used = self.used.wrapping_add(1);
            index
        } else {
            (usize::from(position) - 1) % TITLE_SLOTS
        };
        self.entries[index] = item;
    }

    fn restore(&mut self, position: u16) -> Option<SavedTitle> {
        let (index, popped) = if position == 0 {
            if self.used == 0 {
                return None;
            }
            self.used -= 1;
            (self.used % TITLE_SLOTS, true)
        } else {
            ((usize::from(position) - 1) % TITLE_SLOTS, false)
        };
        let mut item = self.entries[index].clone();
        for offset in 1..TITLE_SLOTS {
            let fallback = &self.entries[(index + TITLE_SLOTS - offset) % TITLE_SLOTS];
            if item.icon == TitlePart::Missing {
                item.icon = fallback.icon.clone();
            }
            if item.window == TitlePart::Missing {
                item.window = fallback.window.clone();
            }
        }
        if popped {
            self.entries[index] = SavedTitle::default();
        }
        Some(item)
    }
}

#[derive(Default)]
struct PaneCallbacks {
    replies: Vec<u8>,
    title: Option<Option<Vec<u8>>>,
    window_title: Option<Vec<u8>>,
    icon_title: Option<Vec<u8>>,
    title_stack: TitleStack,
    resize: Option<(u16, u16)>,
}

fn dec_mode_state(screen: &vt100::Screen, mode: u16) -> Option<bool> {
    match mode {
        1 => Some(screen.application_cursor()),
        6 => Some(screen.origin_mode()),
        25 => Some(!screen.hide_cursor()),
        66 => Some(screen.application_keypad()),
        9 => Some(screen.mouse_protocol_mode() == vt100::MouseProtocolMode::Press),
        47 | 1049 => Some(screen.alternate_screen()),
        1000 => Some(screen.mouse_protocol_mode() == vt100::MouseProtocolMode::PressRelease),
        1002 => Some(screen.mouse_protocol_mode() == vt100::MouseProtocolMode::ButtonMotion),
        1003 => Some(screen.mouse_protocol_mode() == vt100::MouseProtocolMode::AnyMotion),
        1005 => Some(screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Utf8),
        1006 => Some(screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Sgr),
        2004 => Some(screen.bracketed_paste()),
        _ => None,
    }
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
        if first.is_none() && second.is_none() && final_char == 'x' && matches!(params, [[0 | 1]]) {
            let response_mode = params[0][0] + 2;
            self.replies
                .extend_from_slice(format!("\x1b[{response_mode};1;1;112;112;1;0x").as_bytes());
        } else if first == Some(b'>')
            && second.is_none()
            && final_char == 'q'
            && matches!(params, [] | [[0]])
        {
            self.replies.extend_from_slice(
                format!("\x1bP>|Hyperlattice({})\x1b\\", env!("CARGO_PKG_VERSION")).as_bytes(),
            );
        } else if first == Some(b'?') && second == Some(b'$') && final_char == 'p' {
            if let [[mode]] = params {
                let value = dec_mode_state(screen, *mode).map_or(0, |set| if set { 1 } else { 2 });
                self.replies
                    .extend_from_slice(format!("\x1b[?{mode};{value}$y").as_bytes());
            }
        } else if final_char == 'n'
            && ((first.is_none() && second.is_none() && matches!(params, [[5] | [6]]))
                || (first == Some(b'?') && second.is_none() && matches!(params, [[6]])))
        {
            match params {
                [[5]] if first.is_none() => self.replies.extend_from_slice(b"\x1b[0n"),
                [[6]] => {
                    let (row, column) = screen.cursor_report_position();
                    let private = if first == Some(b'?') { "?" } else { "" };
                    self.replies.extend_from_slice(
                        format!("\x1b[{private}{};{}R", row + 1, column + 1).as_bytes(),
                    );
                }
                _ => {}
            }
        } else if first.is_none() && second.is_none() && final_char == 't' {
            let (rows, cols) = screen.size();
            if matches!(params, [[18]]) {
                self.replies
                    .extend_from_slice(format!("\x1b[8;{rows};{cols}t").as_bytes());
            } else if matches!(params, [[19]]) {
                self.replies
                    .extend_from_slice(format!("\x1b[9;{rows};{cols}t").as_bytes());
            } else if matches!(params, [[21]]) {
                self.replies.extend_from_slice(b"\x1b]l");
                if let Some(title) = &self.window_title {
                    self.replies.extend_from_slice(title);
                }
                self.replies.extend_from_slice(b"\x1b\\");
            } else if matches!(params, [[22], [0..=2]] | [[22], [0..=2], [0..=10]]) {
                let mode = params[1][0];
                let position = params
                    .get(2)
                    .and_then(|param| param.first())
                    .copied()
                    .unwrap_or(0);
                let item = SavedTitle {
                    icon: if matches!(mode, 0 | 1) {
                        TitlePart::current(&self.icon_title)
                    } else {
                        TitlePart::Missing
                    },
                    window: if matches!(mode, 0 | 2) {
                        TitlePart::current(&self.window_title)
                    } else {
                        TitlePart::Missing
                    },
                };
                self.title_stack.save(position, item);
            } else if matches!(params, [[23], [0..=2]] | [[23], [0..=2], [0..=10]]) {
                let mode = params[1][0];
                let position = params
                    .get(2)
                    .and_then(|param| param.first())
                    .copied()
                    .unwrap_or(0);
                if let Some(item) = self.title_stack.restore(position) {
                    if matches!(mode, 0 | 1) {
                        match item.icon {
                            TitlePart::Unset => self.icon_title = None,
                            TitlePart::Value(icon) => self.icon_title = Some(icon),
                            TitlePart::Missing => {}
                        }
                    }
                    if matches!(mode, 0 | 2) {
                        match item.window {
                            TitlePart::Unset => {
                                self.window_title = None;
                                self.title = Some(None);
                            }
                            TitlePart::Value(title) => {
                                self.window_title = Some(title.clone());
                                self.title = Some(Some(title));
                            }
                            TitlePart::Missing => {}
                        }
                    }
                }
            }
        } else if first.is_none()
            && second.is_none()
            && final_char == 'c'
            && matches!(params, [] | [[]] | [[0]])
        {
            self.replies.extend_from_slice(b"\x1b[?1;2c");
        } else if first == Some(b'>')
            && second.is_none()
            && final_char == 'c'
            && matches!(params, [] | [[]] | [[0]])
        {
            self.replies.extend_from_slice(b"\x1b[>0;0;0c");
        }
    }

    fn set_window_icon_name(&mut self, _: &mut vt100::Screen, icon_name: &[u8]) {
        self.icon_title = Some(icon_name.to_vec());
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.window_title = Some(title.to_vec());
        self.title = Some(Some(title.to_vec()));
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
    formatted_rows: Option<(u64, u16, u16, Vec<bytes::Bytes>)>,
}

struct PaneHandle {
    id: PaneId,
    session: RwLock<SessionId>,
    label: RwLock<Option<String>>,
    cwd: Option<String>,
    argv: Vec<String>,
    core: Arc<Mutex<PaneCore>>,
    input: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    dirty: Arc<AtomicU64>,
}

impl PaneHandle {
    fn session(&self) -> SessionId {
        self.session.read().unwrap().clone()
    }

    fn set_session(&self, session: SessionId) {
        *self.session.write().unwrap() = session;
    }

    fn info(&self, window: Option<WindowId>) -> PaneInfo {
        let core = self.core.lock().unwrap();
        PaneInfo {
            id: self.id.clone(),
            session: self.session(),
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
            capabilities: vec![
                "move_pane".into(),
                "transfer_window".into(),
                "pane_scrollback".into(),
            ],
            pid: std::process::id(),
            endpoint: self.endpoint.clone(),
            sessions: inner.sessions.len(),
            panes: inner.panes.len(),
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
        Request::MovePane {
            pane,
            session,
            target_session,
        } => move_pane_to_session(&state, &pane, session, &target_session).map(Response::MovedPane),
        Request::TransferWindow {
            window,
            session,
            target_session,
        } => transfer_window_to_session(&state, &window, session, &target_session)
            .map(Response::TransferredWindow),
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
    }
}

fn spawn_process(
    state: &Arc<ServerState>,
    session: &SessionId,
    spawn: &crate::wire::SpawnRequest,
    rows: u16,
    cols: u16,
) -> Result<Arc<PaneHandle>> {
    let id = PaneId::new();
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
        session: RwLock::new(session.clone()),
        label: RwLock::new(spawn.label.clone()),
        cwd: spawn.cwd.clone(),
        argv: spawn.argv.clone(),
        core: Arc::new(Mutex::new(PaneCore {
            parser: vt100::Parser::new_with_callbacks(
                rows,
                cols,
                spawn.scrollback.unwrap_or(state.scrollback),
                PaneCallbacks::default(),
            ),
            status: PaneStatus::Running,
            rows,
            cols,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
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
                if let Some(title_update) = &title {
                    core.title = title_update
                        .as_ref()
                        .map(|title_bytes| String::from_utf8_lossy(title_bytes).into_owned());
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
                let event_session = current_pane_session(&state_for_read, &pane_for_read)
                    .unwrap_or_else(|| session_for_read.clone());
                state_for_read.event_for(
                    "pane_title_changed",
                    Some(&event_session),
                    None,
                    Some(&pane_for_read),
                    serde_json::json!({"title": title.as_ref().map(|bytes| String::from_utf8_lossy(bytes).into_owned())}),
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
        let event_session = current_pane_session(&exit_state, &exit_pane).unwrap_or(exit_session);
        exit_state.event_for(
            "pane_exited",
            Some(&event_session),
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

fn current_pane_session(state: &Arc<ServerState>, pane: &PaneId) -> Option<SessionId> {
    state
        .inner
        .read()
        .unwrap()
        .panes
        .get(pane)
        .map(|pane| pane.session())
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
    let pane = spawn_process(state, &session_id, &spawn, DEFAULT_ROWS, DEFAULT_COLS)?;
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
    };
    {
        let mut inner = state.inner.write().unwrap();
        inner.panes.insert(pane_id.clone(), pane);
        inner.sessions.insert(session_id.clone(), session);
    }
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
                && pane.session() != *session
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
    let pane = spawn_process(state, &session_id, &spawn, DEFAULT_ROWS, DEFAULT_COLS)?;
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

fn move_pane_to_session(
    state: &Arc<ServerState>,
    pane_target: &str,
    session_target: Option<String>,
    target_session: &str,
) -> Result<wire::MovedPane> {
    let pane = resolve_pane(state, Some(pane_target), session_target.as_deref())?;
    let pane_id = pane.id.clone();
    let source_id = pane.session();
    let destination_id = resolve_session(state, Some(target_session))?;
    if source_id == destination_id {
        bail!("pane is already in the target session");
    }

    let (window_id, revision, rows, cols, resize_window, source_destroyed) = {
        let mut inner = state.inner.write().unwrap();
        if !inner.panes.contains_key(&pane_id) {
            bail!("pane is closed");
        }
        if !inner.sessions.contains_key(&destination_id) {
            bail!("target session not found");
        }
        let mut resize_window = None;
        let source_destroyed;
        {
            let source = inner
                .sessions
                .get_mut(&source_id)
                .ok_or_else(|| eyre!("source session not found"))?;
            let mut source_window = None;
            let mut remove_window = None;
            for (window_index, window) in source.windows.iter_mut().enumerate() {
                if window.layout.contains(&pane_id) {
                    source_window = Some(window.id.clone());
                    if matches!(&window.layout, Layout::Pane(id) if id == &pane_id) {
                        remove_window = Some(window_index);
                    } else {
                        window.layout.remove(&pane_id);
                        if window.focused == pane_id {
                            window.focused = window.layout.first_pane().unwrap();
                        }
                        if window.zoomed.as_ref() == Some(&pane_id) {
                            window.zoomed = None;
                        }
                    }
                    break;
                }
            }
            if source_window.is_none() {
                bail!("pane is not placed in the source session");
            }
            if let Some(index) = remove_window {
                source.windows.remove(index);
                if source.active_window >= source.windows.len() {
                    source.active_window = source.windows.len().saturating_sub(1);
                }
            } else {
                resize_window = source_window;
            }
            source.revision += 1;
            source_destroyed = source.windows.is_empty();
        }
        if source_destroyed {
            inner.sessions.remove(&source_id);
        }

        let window_id = WindowId::new();
        let label = pane.label.read().unwrap().clone();
        let (revision, rows, cols) = {
            let destination = inner
                .sessions
                .get_mut(&destination_id)
                .ok_or_else(|| eyre!("target session not found"))?;
            destination.windows.push(Window {
                id: window_id.clone(),
                label,
                layout: Layout::Pane(pane_id.clone()),
                focused: pane_id.clone(),
                zoomed: None,
            });
            destination.active_window = destination.windows.len() - 1;
            destination.revision += 1;
            (destination.revision, destination.rows, destination.cols)
        };
        pane.set_session(destination_id.clone());
        pane.dirty.fetch_add(1, Ordering::Relaxed);
        (
            window_id,
            revision,
            rows,
            cols,
            resize_window,
            source_destroyed,
        )
    };

    if let Some(window_id) = resize_window.as_ref() {
        resize_window_panes(state, &source_id, window_id);
    }
    let _ = pane.resize(rows, cols);
    if source_destroyed {
        state.event_for(
            "session_destroyed",
            Some(&source_id),
            None,
            None,
            serde_json::Value::Null,
        );
    }
    state.event_for(
        "pane_moved",
        Some(&destination_id),
        Some(&window_id),
        Some(&pane_id),
        serde_json::json!({"from": source_id}),
    );
    Ok(wire::MovedPane {
        session_id: destination_id,
        window_id,
        pane_id,
        revision,
    })
}

fn resolve_window_transfer_source(
    state: &Arc<ServerState>,
    window_target: &str,
    session_target: Option<&str>,
) -> Result<SessionId> {
    if session_target.is_some() {
        return resolve_session(state, session_target);
    }
    let inner = state.inner.read().unwrap();
    let matches: Vec<_> = inner
        .sessions
        .values()
        .filter(|session| resolve_window_in(session, Some(window_target)).is_ok())
        .collect();
    match matches.len() {
        0 => Err(eyre!("window not found: {window_target}")),
        1 => Ok(matches[0].id.clone()),
        _ => Err(eyre!("window target is ambiguous: {window_target}")),
    }
}

fn transfer_window_to_session(
    state: &Arc<ServerState>,
    window_target: &str,
    session_target: Option<String>,
    target_session: &str,
) -> Result<wire::TransferredWindow> {
    let source_id =
        resolve_window_transfer_source(state, window_target, session_target.as_deref())?;
    let destination_id = resolve_session(state, Some(target_session))?;
    if source_id == destination_id {
        bail!("window is already in the target session");
    }
    let window_id = {
        let inner = state.inner.read().unwrap();
        let source = inner
            .sessions
            .get(&source_id)
            .ok_or_else(|| eyre!("source session not found"))?;
        let index = resolve_window_in(source, Some(window_target))?;
        source.windows[index].id.clone()
    };

    let (pane_ids, revision, source_destroyed) = {
        let mut inner = state.inner.write().unwrap();
        if !inner.sessions.contains_key(&destination_id) {
            bail!("target session not found");
        }
        let (index, pane_ids) = {
            let source = inner
                .sessions
                .get(&source_id)
                .ok_or_else(|| eyre!("source session not found"))?;
            let Some(index) = source
                .windows
                .iter()
                .position(|window| window.id == window_id)
            else {
                bail!("window is not in the source session");
            };
            (index, source.windows[index].layout.pane_ids())
        };
        if pane_ids.iter().any(|pane| !inner.panes.contains_key(pane)) {
            bail!("window contains a closed pane");
        }
        let source_destroyed;
        let window = {
            let source = inner
                .sessions
                .get_mut(&source_id)
                .ok_or_else(|| eyre!("source session not found"))?;
            let window = source.windows.remove(index);
            if index < source.active_window {
                source.active_window -= 1;
            } else if source.active_window >= source.windows.len() {
                source.active_window = source.windows.len().saturating_sub(1);
            }
            source.revision += 1;
            source_destroyed = source.windows.is_empty();
            window
        };
        if source_destroyed {
            inner.sessions.remove(&source_id);
        }

        let revision = {
            let destination = inner
                .sessions
                .get_mut(&destination_id)
                .ok_or_else(|| eyre!("target session not found"))?;
            destination.windows.push(window);
            destination.active_window = destination.windows.len() - 1;
            destination.revision += 1;
            destination.revision
        };
        for pane in &pane_ids {
            let handle = inner.panes.get(pane).unwrap();
            handle.set_session(destination_id.clone());
            handle.dirty.fetch_add(1, Ordering::Relaxed);
        }
        (pane_ids, revision, source_destroyed)
    };

    resize_window_panes(state, &destination_id, &window_id);
    if source_destroyed {
        state.event_for(
            "session_destroyed",
            Some(&source_id),
            None,
            None,
            serde_json::Value::Null,
        );
    }
    state.event_for(
        "window_transferred",
        Some(&destination_id),
        Some(&window_id),
        None,
        serde_json::json!({"from": source_id, "panes": pane_ids.len()}),
    );
    Ok(wire::TransferredWindow {
        session_id: destination_id,
        window_id,
        pane_ids,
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
        if session_id.as_ref().is_some_and(|id| pane.session() != *id) {
            continue;
        }
        let window = inner
            .sessions
            .get(&pane.session())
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
        .get(&pane.session())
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
        let session_id = handle.session();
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
        .get_mut(&pane.session())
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
    resize_window_panes(state, &pane.session(), &window_id);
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
    let session = inner.sessions.get_mut(&pane.session()).unwrap();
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
        .get_mut(&pane.session())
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
                && pane.session() != *session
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
                if last.as_ref() == Some(&version) {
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
            None => {
                let frame = Frame {
                    kind: wire::FRAME_SNAPSHOT_END,
                    payload: bytes::Bytes::new(),
                };
                let _ = outgoing.try_send(frame);
                break;
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct SnapshotVersion {
    revision: u64,
    window: WindowId,
    panes: Vec<(PaneId, u64)>,
}

fn build_snapshot(
    state: &Arc<ServerState>,
    session_id: &SessionId,
) -> Option<(SnapshotVersion, Snapshot)> {
    let (revision, window_id, session_label, window_label, focused, zoomed, area, pane_handles) = {
        let inner = state.inner.read().unwrap();
        let session = inner.sessions.get(session_id)?;
        let window = session.windows.get(session.active_window)?;
        let area = Rect {
            x: 0,
            y: 0,
            cols: session.cols,
            rows: session.rows,
        };
        let pane_rects = layout_rects(&window.layout, area);
        let mut pane_handles = Vec::with_capacity(pane_rects.len());
        for (pane_id, rect) in pane_rects {
            if let Some(handle) = inner.panes.get(&pane_id).cloned() {
                pane_handles.push((pane_id, rect, handle));
            }
        }
        (
            session.revision,
            window.id.clone(),
            session
                .label
                .clone()
                .unwrap_or_else(|| session.id.short().to_owned()),
            window
                .label
                .clone()
                .unwrap_or_else(|| window.id.short().to_owned()),
            window.focused.clone(),
            window.zoomed.clone(),
            area,
            pane_handles,
        )
    };
    let mut panes = Vec::with_capacity(pane_handles.len());
    let mut pane_versions = Vec::with_capacity(pane_handles.len());
    for (pane_id, mut rect, handle) in pane_handles {
        let pane_dirty = handle.dirty.load(Ordering::Relaxed);
        pane_versions.push((pane_id.clone(), pane_dirty));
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
        let mut core = handle.core.lock().unwrap();
        let rows = match &core.formatted_rows {
            Some((cached_dirty, cached_rows, cached_cols, rows))
                if *cached_dirty == pane_dirty
                    && *cached_rows == core.rows
                    && *cached_cols == core.cols =>
            {
                rows.clone()
            }
            _ => {
                let rows = pane_rows(core.parser.screen(), core.cols, core.rows);
                core.formatted_rows = Some((pane_dirty, core.rows, core.cols, rows.clone()));
                rows
            }
        };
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
        SnapshotVersion {
            revision,
            window: window_id,
            panes: pane_versions,
        },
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

#[cfg(test)]
mod tests {
    use super::{PaneCallbacks, TITLE_SLOTS};

    #[test]
    fn device_attribute_queries_receive_replies() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[c");
        parser.process(b"\x1b[>c");
        assert_eq!(
            parser.callbacks().replies,
            b"\x1b[?1;2c\x1b[>0;0;0c".to_vec()
        );
    }

    #[test]
    fn cursor_and_size_queries_receive_replies() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[?6n");
        parser.process(b"\x1b[18t");
        parser.process(b"\x1b[19t");
        assert_eq!(
            parser.callbacks().replies,
            b"\x1b[?1;1R\x1b[8;4;8t\x1b[9;4;8t".to_vec()
        );
    }

    #[test]
    fn cursor_reports_clamp_pending_wrap_columns() {
        let mut parser = vt100::Parser::new_with_callbacks(1, 4, 0, PaneCallbacks::default());
        parser.process(b"abcd\x1b[6n");
        assert_eq!(parser.callbacks().replies, b"\x1b[1;4R".to_vec());
    }

    #[test]
    fn cursor_reports_are_relative_in_origin_mode() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[2;3r\x1b[?6h\x1b[1;1H\x1b[?6n");
        assert_eq!(parser.callbacks().replies, b"\x1b[?1;1R".to_vec());
    }

    #[test]
    fn terminal_parameter_queries_receive_replies() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[0x\x1b[1x");
        assert_eq!(
            parser.callbacks().replies,
            b"\x1b[2;1;1;112;112;1;0x\x1b[3;1;1;112;112;1;0x".to_vec()
        );
    }

    #[test]
    fn terminal_version_queries_receive_replies() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[>0q");
        assert_eq!(
            parser.callbacks().replies,
            format!("\x1bP>|Hyperlattice({})\x1b\\", env!("CARGO_PKG_VERSION")).into_bytes()
        );
    }

    #[test]
    fn dec_private_mode_queries_receive_replies() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b=\x1b[?2004h\x1b[?25l\x1b[?1006h");
        parser.process(b"\x1b[?2004$p\x1b[?25$p\x1b[?1006$p\x1b[?66$p\x1b[?69$p");
        assert_eq!(
            parser.callbacks().replies,
            b"\x1b[?2004;1$y\x1b[?25;2$y\x1b[?1006;1$y\x1b[?66;1$y\x1b[?69;0$y".to_vec()
        );
    }

    #[test]
    fn window_title_queries_receive_replies() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b]0;build shell\x07\x1b[21t");
        assert_eq!(
            parser.callbacks().replies,
            b"\x1b]lbuild shell\x1b\\".to_vec()
        );
    }

    #[test]
    fn window_titles_can_be_pushed_and_restored() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b]0;first\x07\x1b[22;2t\x1b]0;second\x07\x1b[23;2t");
        assert_eq!(parser.callbacks().title, Some(Some(b"first".to_vec())));
    }

    #[test]
    fn window_titles_support_terminfo_stack_parameters() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b]0;first\x07\x1b[22;2;0t\x1b]0;second\x07\x1b[23;2;0t");
        assert_eq!(parser.callbacks().title, Some(Some(b"first".to_vec())));
    }

    #[test]
    fn icon_title_restore_does_not_replace_the_window_title() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(
            b"\x1b]2;first window\x07\x1b]1;first icon\x07\x1b[22;1t\x1b]1;second icon\x07\x1b]2;second window\x07\x1b[23;1t",
        );
        assert_eq!(
            parser.callbacks().title,
            Some(Some(b"second window".to_vec()))
        );
    }

    #[test]
    fn unset_window_titles_restore_as_unset() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[22;2t\x1b]0;temporary\x07\x1b[23;2t");
        assert_eq!(parser.callbacks().title, Some(None));
    }

    #[test]
    fn window_title_save_stack_is_bounded() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        for _ in 0..TITLE_SLOTS + 8 {
            parser.process(b"\x1b[22;2t");
        }
        assert_eq!(parser.callbacks().title_stack.entries.len(), TITLE_SLOTS);
    }

    #[test]
    fn numbered_window_title_saves_update_the_stack() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(
            b"\x1b]0;first\x07\x1b[22;2t\x1b]0;replacement\x07\x1b[22;2;1t\x1b]0;temporary\x07\x1b[23;2t",
        );
        assert_eq!(
            parser.callbacks().title,
            Some(Some(b"replacement".to_vec()))
        );
    }

    #[test]
    fn selective_window_title_pops_consume_stack_entries() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(
            b"\x1b]2;first window\x07\x1b]1;first icon\x07\x1b[22;0t\x1b]2;second window\x07\x1b]1;second icon\x07\x1b[22;0t\x1b[23;1t\x1b[23;2t",
        );
        assert_eq!(
            parser.callbacks().title,
            Some(Some(b"first window".to_vec()))
        );
    }
}

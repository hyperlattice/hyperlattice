use crate::model::{
    CaptureFormat, DEFAULT_COLS, DEFAULT_ROWS, Event, Layout, PaneActivityInfo, PaneId, PaneInfo,
    PaneStatus, Rect, SessionId, SessionInfo, SessionInspection, SplitAxis, SplitDirection,
    WindowId, WindowInfo, WindowLayoutPreset, even_layout, layout_rects,
};
use crate::render::{
    Snapshot, SnapshotPane, capture_html, capture_text, capture_vt, encode_snapshot, pane_rows,
};
use crate::wire::{
    self, AttachAccept, ClipboardContents, CreatedPane, CreatedSession, Frame, MAX_CLIPBOARD_BYTES,
    PaneCwdResult, RenameResult, Request, RequestEnvelope, Response, ResponseEnvelope,
    ServerStatus, WaitResult,
};
use base64::Engine as _;
use eyre::{Context as _, Result, bail, eyre};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenOptions {
    pub host: std::net::IpAddr,
    pub port: u16,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port: 0,
        }
    }
}

pub async fn run_server(root: PathBuf, scrollback: usize) -> Result<()> {
    run_server_with_listen(root, scrollback, ListenOptions::default()).await
}

pub async fn run_server_with_listen(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
) -> Result<()> {
    run_server_with_idle_timeout(root, scrollback, listen, configured_idle_timeout()).await
}

#[doc(hidden)]
pub async fn run_server_with_idle_timeout(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    idle_timeout: Duration,
) -> Result<()> {
    std::fs::create_dir_all(&root)
        .with_context(|| format!("could not create {}", root.display()))?;
    let listener = TcpListener::bind((listen.host, listen.port)).await?;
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
        root.clone(),
        endpoint,
        file.token.clone(),
        scrollback,
        file.started,
        idle_timeout,
    ));
    spawn_idle_monitor(&state);
    let shutdown = Arc::clone(&state.shutdown);
    let accept_state = Arc::clone(&state);
    tokio::spawn(async move {
        shutdown.notified().await;
        accept_state.persist_automations();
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
    start_detached_with_listen(root, ListenOptions::default()).await
}

pub async fn start_detached_with_listen(root: &Path, listen: ListenOptions) -> Result<()> {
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
        .arg("--host")
        .arg(listen.host.to_string())
        .arg("--port")
        .arg(listen.port.to_string());
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(err));
    let child = command.spawn()?;
    eprintln!("started mux server pid {}", child.id());
    Ok(())
}

#[derive(Clone)]
struct Session {
    id: SessionId,
    label: Option<String>,
    windows: Vec<Window>,
    active_window: usize,
    revision: u64,
    rows: u16,
    cols: u16,
}

#[derive(Clone)]
struct Window {
    id: WindowId,
    label: Option<String>,
    layout: Layout,
    focused: PaneId,
    previous_focused: Option<PaneId>,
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

type SharedClipboard = Arc<RwLock<Option<ClipboardData>>>;

#[derive(Clone, Debug)]
struct ClipboardData {
    selection: String,
    encoded: Arc<str>,
    byte_len: usize,
    paste_cache: Arc<Mutex<Option<(u8, bytes::Bytes)>>>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

fn clipboard_data(selection: String, encoded: &str) -> Result<ClipboardData> {
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(&decoded);
    Ok(ClipboardData {
        selection,
        encoded: encoded.into(),
        byte_len: decoded.len(),
        paste_cache: Arc::new(Mutex::new(None)),
        updated_at: chrono::Utc::now(),
    })
}

fn clipboard_paste_payload(encoded: &str, selection: u8) -> bytes::Bytes {
    let mut payload = Vec::with_capacity(encoded.len() + 8);
    payload.extend_from_slice(b"\x1b]52;");
    payload.push(selection);
    payload.push(b';');
    payload.extend_from_slice(encoded.as_bytes());
    payload.push(b'\x07');
    payload.into()
}

struct PaneCallbacks {
    replies: Vec<u8>,
    reply_chunks: Vec<bytes::Bytes>,
    title: Option<Option<Vec<u8>>>,
    window_title: Option<Vec<u8>>,
    icon_title: Option<Vec<u8>>,
    title_stack: TitleStack,
    resize: Option<(u16, u16)>,
    clipboard: SharedClipboard,
    copied: Option<(String, usize)>,
    program_records: BTreeMap<String, crate::model::ProgramStatusRecord>,
    program_record_updates: BTreeMap<String, u64>,
    next_program_record_update: u64,
    program_status_changed: bool,
    program_status_reports: Vec<crate::model::ProgramStatusRecord>,
    program_activity_records: Vec<Option<crate::model::ProgramStatusRecord>>,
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
impl PaneCallbacks {
    fn new(clipboard: SharedClipboard) -> Self {
        Self {
            replies: Vec::new(),
            title: None,
            window_title: None,
            icon_title: None,
            title_stack: TitleStack::default(),
            resize: None,
            clipboard,
            copied: None,
            reply_chunks: Vec::new(),
            program_records: BTreeMap::new(),
            program_record_updates: BTreeMap::new(),
            next_program_record_update: 0,
            program_status_changed: false,
            program_status_reports: Vec::new(),
            program_activity_records: Vec::new(),
        }
    }

    fn note_program_records_changed(&mut self) {
        if self.program_activity_records.len() >= 256 {
            self.program_activity_records.remove(0);
        }
        self.program_activity_records
            .push(effective_program_record(&self.program_records).cloned());
    }

    fn clear_transient_program_records(&mut self) {
        let before = self.program_records.len();
        self.program_records.retain(|_, record| {
            !matches!(
                record.state,
                crate::model::ProgramState::Working | crate::model::ProgramState::Blocked
            )
        });
        self.program_record_updates
            .retain(|id, _| self.program_records.contains_key(id));
        if before != self.program_records.len() {
            self.program_status_changed = true;
            self.note_program_records_changed();
        }
    }

    fn clear_program_record_tree(&mut self, id: &str) {
        let before = self.program_records.len();
        if id.is_empty() {
            self.program_records.clear();
            self.program_record_updates.clear();
        } else {
            let prefix = format!("{id}/");
            self.program_records
                .retain(|key, _| key != id && !key.starts_with(&prefix));
            self.program_record_updates
                .retain(|key, _| key != id && !key.starts_with(&prefix));
        }
        if before != self.program_records.len() {
            self.program_status_changed = true;
            self.note_program_records_changed();
        }
    }

    fn insert_program_record(&mut self, record: crate::model::ProgramStatusRecord) {
        let id = record.id.clone();
        if !self.program_records.contains_key(&id)
            && self.program_records.len() >= 256
            && let Some((evict, _)) = self
                .program_record_updates
                .iter()
                .min_by_key(|(_, updated)| *updated)
                .map(|(id, updated)| (id.clone(), *updated))
        {
            self.program_records.remove(&evict);
            self.program_record_updates.remove(&evict);
        }
        let changed = self.program_records.get(&id) != Some(&record);
        self.program_status_changed |= changed;
        if changed {
            if self.program_status_reports.len() >= 256 {
                self.program_status_reports.remove(0);
            }
            self.program_status_reports.push(record.clone());
        }
        self.program_records.insert(id.clone(), record);
        self.program_record_updates
            .insert(id, self.next_program_record_update);
        self.next_program_record_update = self.next_program_record_update.wrapping_add(1);
        if changed {
            self.note_program_records_changed();
        }
    }

    fn apply_program_status_report(&mut self, body: &[u8]) {
        if body.len() + 9 > 4096 {
            return;
        }
        let mut state = None;
        let mut clear = false;
        let mut id = String::new();
        let mut kind = None;
        let mut progress = None;
        let mut app = None;
        let mut title = None;
        let mut message = None;
        let mut discard = false;

        for pair in body.split(|byte| *byte == b':') {
            let Some(equals) = pair.iter().position(|byte| *byte == b'=') else {
                continue;
            };
            let key = trim_ascii(&pair[..equals]);
            let value = trim_ascii(&pair[equals + 1..]);
            if key.len() > 16 {
                discard = true;
                continue;
            }
            if key.is_empty()
                || !key.iter().all(u8::is_ascii_lowercase)
                || !value.iter().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(byte, b'_' | b'.' | b',' | b'+' | b'/' | b'=' | b'-')
                })
            {
                continue;
            }
            match key {
                b"state" => match value {
                    b"idle" => {
                        state = Some(crate::model::ProgramState::Idle);
                        clear = false;
                    }
                    b"working" => {
                        state = Some(crate::model::ProgramState::Working);
                        clear = false;
                    }
                    b"done" => {
                        state = Some(crate::model::ProgramState::Done);
                        clear = false;
                    }
                    b"blocked" => {
                        state = Some(crate::model::ProgramState::Blocked);
                        clear = false;
                    }
                    b"error" => {
                        state = Some(crate::model::ProgramState::Error);
                        clear = false;
                    }
                    b"clear" => clear = true,
                    _ => return,
                },
                b"id" => {
                    let Ok(value) = std::str::from_utf8(value) else {
                        return;
                    };
                    if !valid_program_status_id(value) {
                        return;
                    }
                    id = value.to_owned();
                }
                b"kind" => {
                    kind = match value {
                        b"permission" => Some(crate::model::ProgramBlockedKind::Permission),
                        b"question" => Some(crate::model::ProgramBlockedKind::Question),
                        b"auth" => Some(crate::model::ProgramBlockedKind::Auth),
                        _ => None,
                    };
                }
                b"progress" => {
                    progress = std::str::from_utf8(value)
                        .ok()
                        .and_then(|value| value.parse::<u8>().ok())
                        .filter(|value| *value <= 100);
                }
                b"app" => {
                    app = std::str::from_utf8(value)
                        .ok()
                        .filter(|value| valid_program_status_app(value))
                        .map(str::to_owned);
                }
                b"title" => match decode_program_status_text(value, 192) {
                    Some(text) => title = Some(text),
                    None => discard = true,
                },
                b"msg" => match decode_program_status_text(value, 2048) {
                    Some(text) => message = Some(text),
                    None => discard = true,
                },
                _ => {}
            }
        }

        if discard {
            return;
        }
        if clear {
            self.clear_program_record_tree(&id);
            return;
        }
        let Some(state) = state else {
            return;
        };
        if state != crate::model::ProgramState::Blocked {
            kind = None;
        }
        if !matches!(
            state,
            crate::model::ProgramState::Working | crate::model::ProgramState::Blocked
        ) {
            progress = None;
        }
        let record = crate::model::ProgramStatusRecord {
            id: id.clone(),
            state,
            kind,
            progress,
            app,
            title,
            message,
        };
        self.insert_program_record(record);
    }
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn valid_program_status_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id.split('/').count() <= 8
        && id.split('/').all(|segment| {
            (1..=32).contains(&segment.len())
                && segment.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-')
                })
        })
}

fn valid_program_status_app(app: &str) -> bool {
    (1..=32).contains(&app.len())
        && app
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-'))
}

fn decode_program_status_text(encoded: &[u8], max_bytes: usize) -> Option<String> {
    if encoded.len() > max_bytes.div_ceil(3) * 4 {
        return None;
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
        .ok()?;
    if decoded.len() > max_bytes {
        return None;
    }
    let text = String::from_utf8(decoded).ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    Some(
        text.chars()
            .filter(|character| {
                !matches!(
                    *character as u32,
                    0x200b..=0x200f | 0x202a..=0x202e | 0x2066..=0x2069 | 0xfeff
                )
            })
            .collect(),
    )
}
impl Window {
    fn focus_pane(&mut self, pane: &PaneId) {
        if self.focused == *pane {
            return;
        }
        self.previous_focused = Some(self.focused.clone());
        self.focused = pane.clone();
        if self.zoomed.as_ref() != Some(pane) {
            self.zoomed = None;
        }
    }
}

impl Default for PaneCallbacks {
    fn default() -> Self {
        Self::new(Arc::new(RwLock::new(None)))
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

    fn resize(&mut self, screen: &mut vt100::Screen, request: (u16, u16)) {
        if request.0 == 0 || request.1 == 0 {
            return;
        }
        screen.set_size(request.0, request.1);
        self.resize = Some(request);
    }

    fn full_reset(&mut self, _: &mut vt100::Screen) {
        if !self.program_records.is_empty() {
            self.program_status_changed = true;
            self.program_records.clear();
            self.program_record_updates.clear();
            self.note_program_records_changed();
        }
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        match params {
            [b"7501", b"?"] => {
                self.replies.extend_from_slice(
                    b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\",
                );
            }
            [b"7501", body] => self.apply_program_status_report(body),
            [b"133", b"A", ..] => self.clear_transient_program_records(),
            _ => {}
        }
    }

    fn copy_to_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8], data: &[u8]) {
        let Ok(encoded) = std::str::from_utf8(data) else {
            return;
        };
        if encoded.len() > wire::clipboard_encoded_len(MAX_CLIPBOARD_BYTES)
            || wire::clipboard_decoded_len(encoded).is_none_or(|len| len > MAX_CLIPBOARD_BYTES)
        {
            return;
        }
        let selection = String::from_utf8_lossy(ty).into_owned();
        let Ok(data) = clipboard_data(selection.clone(), encoded) else {
            return;
        };
        let byte_len = data.byte_len;
        *self.clipboard.write().unwrap() = Some(data);
        self.copied = Some((selection, byte_len));
    }

    fn paste_from_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8]) {
        let clipboard = self.clipboard.read().unwrap().clone();
        let selection = ty
            .iter()
            .copied()
            .find(|byte| b"cpqs01234567".contains(byte))
            .unwrap_or(b'c');
        let payload = if let Some(clipboard) = clipboard {
            let mut cache = clipboard.paste_cache.lock().unwrap();
            if cache
                .as_ref()
                .is_none_or(|(cached, _)| *cached != selection)
            {
                *cache = Some((
                    selection,
                    clipboard_paste_payload(&clipboard.encoded, selection),
                ));
            }
            cache.as_ref().unwrap().1.clone()
        } else {
            clipboard_paste_payload("", selection)
        };
        if !self.replies.is_empty() {
            self.reply_chunks
                .push(bytes::Bytes::from(std::mem::take(&mut self.replies)));
        }
        self.reply_chunks.push(payload);
    }

    fn color_palette_query(&mut self, _: &mut vt100::Screen, index: u8, bel_terminated: bool) {
        let (red, green, blue) = ansi_palette_color(index);
        let terminator = if bel_terminated { "\x07" } else { "\x1b\\" };
        self.replies.extend_from_slice(
            format!(
                "\x1b]4;{index};rgb:{:04x}/{:04x}/{:04x}{terminator}",
                u16::from(red) * 257,
                u16::from(green) * 257,
                u16::from(blue) * 257,
            )
            .as_bytes(),
        );
    }
}

fn ansi_palette_color(index: u8) -> (u8, u8, u8) {
    const ANSI: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (128, 0, 0),
        (0, 128, 0),
        (128, 128, 0),
        (0, 0, 128),
        (128, 0, 128),
        (0, 128, 128),
        (192, 192, 192),
        (128, 128, 128),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (0, 0, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if index < 16 {
        return ANSI[index as usize];
    }
    if index < 232 {
        let cube = index - 16;
        (
            CUBE_LEVELS[(cube / 36) as usize],
            CUBE_LEVELS[((cube / 6) % 6) as usize],
            CUBE_LEVELS[(cube % 6) as usize],
        )
    } else {
        let level = 8 + (index - 232) * 10;
        (level, level, level)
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
    last_output_at: Instant,
    output_generation: u64,
    idle_reported: bool,
    last_activity: crate::model::PaneActivity,
    pending_activity_events: Vec<(crate::model::PaneActivity, crate::model::PaneActivity)>,
}

fn effective_program_record(
    records: &BTreeMap<String, crate::model::ProgramStatusRecord>,
) -> Option<&crate::model::ProgramStatusRecord> {
    records.values().min_by_key(|record| match record.state {
        crate::model::ProgramState::Blocked => 0,
        crate::model::ProgramState::Error => 1,
        crate::model::ProgramState::Working => 2,
        crate::model::ProgramState::Done => 3,
        crate::model::ProgramState::Idle => 4,
    })
}

fn program_records_with_inherited_apps(
    records: &BTreeMap<String, crate::model::ProgramStatusRecord>,
) -> Vec<crate::model::ProgramStatusRecord> {
    records
        .values()
        .map(|record| {
            let mut record = record.clone();
            if record.app.is_none() && !record.id.is_empty() {
                let mut parent = record.id.as_str();
                while let Some((ancestor, _)) = parent.rsplit_once('/') {
                    if let Some(app) = records.get(ancestor).and_then(|parent| parent.app.as_ref())
                    {
                        record.app = Some(app.clone());
                        break;
                    }
                    parent = ancestor;
                }
                if record.app.is_none()
                    && let Some(app) = records.get("").and_then(|root| root.app.as_ref())
                {
                    record.app = Some(app.clone());
                }
            }
            record
        })
        .collect()
}

struct ProgramStatusChange {
    records: Vec<crate::model::ProgramStatusRecord>,
    reports: Vec<crate::model::ProgramStatusRecord>,
    activity_records: Vec<Option<crate::model::ProgramStatusRecord>>,
}

fn take_program_status_change(core: &mut PaneCore) -> Option<ProgramStatusChange> {
    let callbacks = core.parser.callbacks_mut();
    if !std::mem::take(&mut callbacks.program_status_changed) {
        return None;
    }
    Some(ProgramStatusChange {
        records: program_records_with_inherited_apps(&callbacks.program_records),
        reports: std::mem::take(&mut callbacks.program_status_reports),
        activity_records: std::mem::take(&mut callbacks.program_activity_records),
    })
}

fn pane_activity_with_record(
    core: &PaneCore,
    idle_timeout: Duration,
    record: Option<&crate::model::ProgramStatusRecord>,
) -> crate::model::PaneActivity {
    if let Some(record) = record {
        match record.state {
            crate::model::ProgramState::Done => return crate::model::PaneActivity::Done,
            crate::model::ProgramState::Error => return crate::model::PaneActivity::Error,
            _ => {}
        }
    }
    match core.status {
        PaneStatus::Exited(_) => return crate::model::PaneActivity::Exited,
        PaneStatus::Closed => return crate::model::PaneActivity::Closed,
        PaneStatus::Running => {}
    }
    if let Some(record) = record {
        return match record.state {
            crate::model::ProgramState::Blocked => match record.kind {
                Some(crate::model::ProgramBlockedKind::Permission) => {
                    crate::model::PaneActivity::WaitingForApproval
                }
                _ => crate::model::PaneActivity::WaitingForInput,
            },
            crate::model::ProgramState::Working => crate::model::PaneActivity::Working,
            crate::model::ProgramState::Idle => crate::model::PaneActivity::Idle,
            crate::model::ProgramState::Done => crate::model::PaneActivity::Done,
            crate::model::ProgramState::Error => crate::model::PaneActivity::Error,
        };
    }
    if core.last_output_at.elapsed() >= idle_timeout {
        crate::model::PaneActivity::Idle
    } else {
        crate::model::PaneActivity::Running
    }
}

fn pane_activity(core: &PaneCore, idle_timeout: Duration) -> crate::model::PaneActivity {
    let record = effective_program_record(&core.parser.callbacks().program_records);
    pane_activity_with_record(core, idle_timeout, record)
}

fn pane_heuristic_idle(core: &PaneCore, idle_timeout: Duration) -> bool {
    matches!(core.status, PaneStatus::Running)
        && effective_program_record(&core.parser.callbacks().program_records).is_none()
        && core.last_output_at.elapsed() >= idle_timeout
}

fn queue_activity_transition(core: &mut PaneCore, activity: crate::model::PaneActivity) -> bool {
    if activity == core.last_activity {
        return false;
    }
    let previous = std::mem::replace(&mut core.last_activity, activity);
    core.pending_activity_events.push((previous, activity));
    true
}

fn queue_pane_activity(
    state: &Arc<ServerState>,
    pane: &Arc<PaneHandle>,
    activity_records: &[Option<crate::model::ProgramStatusRecord>],
) -> bool {
    let mut core = pane.core.lock().unwrap();
    let mut queued = false;
    for record in activity_records {
        let activity = pane_activity_with_record(&core, state.idle_timeout, record.as_ref());
        queued |= queue_activity_transition(&mut core, activity);
    }
    let activity = pane_activity(&core, state.idle_timeout);
    queued | queue_activity_transition(&mut core, activity)
}

fn emit_pane_activity_change(
    state: &Arc<ServerState>,
    pane: &Arc<PaneHandle>,
    window: Option<&WindowId>,
    previous: crate::model::PaneActivity,
    activity: crate::model::PaneActivity,
) {
    let session = pane.session_id();
    state.event_for(
        "pane_activity_changed",
        Some(&session),
        window,
        Some(&pane.id),
        serde_json::json!({"previous": previous, "activity": activity}),
    );
}

fn publish_pane_activity_events(
    state: &Arc<ServerState>,
    pane: &Arc<PaneHandle>,
    window: Option<&WindowId>,
) {
    if !pane.activity_events_ready.load(Ordering::Relaxed) {
        return;
    }
    let _guard = pane.activity_publish_lock.lock().unwrap();
    loop {
        let events = {
            let mut core = pane.core.lock().unwrap();
            std::mem::take(&mut core.pending_activity_events)
        };
        if events.is_empty() {
            break;
        }
        for (previous, activity) in events {
            emit_pane_activity_change(state, pane, window, previous, activity);
        }
    }
}

fn update_pane_activity_in_window(
    state: &Arc<ServerState>,
    pane: &Arc<PaneHandle>,
    window: Option<&WindowId>,
) {
    if queue_pane_activity(state, pane, &[]) {
        publish_pane_activity_events(state, pane, window);
    }
}

fn update_pane_activity(state: &Arc<ServerState>, pane: &Arc<PaneHandle>) {
    update_pane_activity_with_records(state, pane, &[]);
}

fn update_pane_activity_with_records(
    state: &Arc<ServerState>,
    pane: &Arc<PaneHandle>,
    activity_records: &[Option<crate::model::ProgramStatusRecord>],
) {
    if !queue_pane_activity(state, pane, activity_records) {
        return;
    }
    let session = pane.session_id();
    let window = window_for_pane(state, &session, &pane.id);
    publish_pane_activity_events(state, pane, window.as_ref());
}

struct PaneHandle {
    id: PaneId,
    session: RwLock<SessionId>,
    label: RwLock<Option<String>>,
    cwd: Option<String>,
    pid: Option<u32>,
    argv: Vec<String>,
    core: Arc<Mutex<PaneCore>>,
    input: Mutex<Option<std::sync::mpsc::SyncSender<bytes::Bytes>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    input_locked: AtomicBool,
    dirty: Arc<AtomicU64>,
    idle_timeout: Duration,
    activity_events_ready: AtomicBool,
    activity_publish_lock: Mutex<()>,
}

impl PaneHandle {
    fn session_id(&self) -> SessionId {
        self.session.read().unwrap().clone()
    }

    fn info(&self, window: Option<WindowId>) -> PaneInfo {
        self.info_with_session(self.session_id(), window)
    }

    fn info_with_session(&self, session: SessionId, window: Option<WindowId>) -> PaneInfo {
        let core = self.core.lock().unwrap();
        PaneInfo {
            id: self.id.clone(),
            session,
            window,
            label: self.label.read().unwrap().clone(),
            status: core.status.clone(),
            activity: pane_activity(&core, self.idle_timeout),
            program_records: program_records_with_inherited_apps(
                &core.parser.callbacks().program_records,
            ),
            rows: core.rows,
            cols: core.cols,
            output_bytes: core.output_bytes,
            pid: self.pid,
            cwd: self.cwd.clone(),
            command: self.argv.clone(),
            title: core.title.clone(),
            input_locked: self.input_locked.load(Ordering::Relaxed),
        }
    }

    fn activity_info_with_session(
        &self,
        session: SessionId,
        window: Option<WindowId>,
    ) -> PaneActivityInfo {
        let core = self.core.lock().unwrap();
        PaneActivityInfo {
            id: self.id.clone(),
            session,
            window,
            status: core.status.clone(),
            activity: pane_activity(&core, self.idle_timeout),
            program_records: program_records_with_inherited_apps(
                &core.parser.callbacks().program_records,
            ),
        }
    }

    fn write_input(&self, bytes: bytes::Bytes) -> Result<()> {
        if self.input_locked.load(Ordering::Relaxed) {
            bail!("pane {} input is locked", self.id);
        }
        let input = self.input.lock().unwrap().clone();
        let Some(input) = input else {
            bail!("pane {} is closed", self.id);
        };
        input
            .try_send(bytes)
            .map_err(|_| eyre!("pane {} input queue is full or closed", self.id))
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

const MAX_AUTOMATION_PROCESSES: usize = 16;

struct AutomationInflightGuard(Arc<AtomicUsize>);

impl Drop for AutomationInflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Tombstone {
    kind: String,
    status: Option<i32>,
    sequence: u64,
}

type PaneTargetIndex = hashbrown::HashMap<String, Vec<PaneId>>;
type SessionTargetIndex = hashbrown::HashMap<String, Vec<SessionId>>;

struct Inner {
    sessions: HashMap<SessionId, Session>,
    session_target_index: SessionTargetIndex,
    panes: HashMap<PaneId, Arc<PaneHandle>>,
    pane_target_index: PaneTargetIndex,
    tombstones: HashMap<String, Tombstone>,
    next_tombstone: u64,
}

impl Inner {
    fn insert_indexed<T: Clone + PartialEq>(
        index: &mut hashbrown::HashMap<String, Vec<T>>,
        key: String,
        id: &T,
    ) {
        index.entry(key).or_default().push(id.clone());
    }

    fn remove_indexed<T: PartialEq>(
        index: &mut hashbrown::HashMap<String, Vec<T>>,
        key: &str,
        id: &T,
    ) {
        if let Some(entries) = index.get_mut(key) {
            if let Some(position) = entries.iter().position(|entry| entry == id) {
                entries.remove(position);
            }
            if entries.is_empty() {
                index.remove(key);
            }
        }
    }

    fn pane_prefix_key(pane: &PaneId) -> String {
        pane.suffix()
            .chars()
            .filter(|ch| *ch != '-')
            .take(6)
            .collect()
    }

    fn index_pane(&mut self, pane: &PaneHandle) {
        Self::insert_indexed(
            &mut self.pane_target_index,
            pane.id.short().to_owned(),
            &pane.id,
        );
        Self::insert_indexed(
            &mut self.pane_target_index,
            Self::pane_prefix_key(&pane.id),
            &pane.id,
        );
        if let Some(label) = pane.label.read().unwrap().clone()
            && label.len() == 6
        {
            Self::insert_indexed(&mut self.pane_target_index, label, &pane.id);
        }
    }

    fn unindex_pane(&mut self, pane: &PaneHandle) {
        Self::remove_indexed(&mut self.pane_target_index, pane.id.short(), &pane.id);
        let prefix = Self::pane_prefix_key(&pane.id);
        Self::remove_indexed(&mut self.pane_target_index, &prefix, &pane.id);
        if let Some(label) = pane.label.read().unwrap().clone() {
            Self::remove_indexed(&mut self.pane_target_index, &label, &pane.id);
        }
    }

    fn reindex_pane_label(&mut self, pane: &PaneHandle, old: Option<String>, new: Option<String>) {
        if old == new {
            return;
        }
        if let Some(old) = old {
            Self::remove_indexed(&mut self.pane_target_index, &old, &pane.id);
        }
        if let Some(new) = new
            && new.len() == 6
        {
            Self::insert_indexed(&mut self.pane_target_index, new, &pane.id);
        }
    }

    fn session_prefix_key(session: &SessionId) -> String {
        session
            .suffix()
            .chars()
            .filter(|ch| *ch != '-')
            .take(6)
            .collect()
    }

    fn index_session(&mut self, session: &Session) {
        Self::insert_indexed(
            &mut self.session_target_index,
            session.id.short().to_owned(),
            &session.id,
        );
        Self::insert_indexed(
            &mut self.session_target_index,
            Self::session_prefix_key(&session.id),
            &session.id,
        );
        if let Some(label) = &session.label
            && label.len() == 6
        {
            Self::insert_indexed(&mut self.session_target_index, label.clone(), &session.id);
        }
    }

    fn unindex_session(&mut self, session: &Session) {
        Self::remove_indexed(
            &mut self.session_target_index,
            session.id.short(),
            &session.id,
        );
        let prefix = Self::session_prefix_key(&session.id);
        Self::remove_indexed(&mut self.session_target_index, &prefix, &session.id);
        if let Some(label) = &session.label {
            Self::remove_indexed(&mut self.session_target_index, label, &session.id);
        }
    }

    fn reindex_session_label(
        &mut self,
        session: &SessionId,
        old: Option<String>,
        new: Option<String>,
    ) {
        if old == new {
            return;
        }
        if let Some(old) = old {
            Self::remove_indexed(&mut self.session_target_index, &old, session);
        }
        if let Some(new) = new
            && new.len() == 6
        {
            Self::insert_indexed(&mut self.session_target_index, new, session);
        }
    }

    fn remove_session(&mut self, id: &SessionId) -> Option<Session> {
        let session = self.sessions.remove(id)?;
        self.unindex_session(&session);
        Some(session)
    }

    fn insert_tombstone(&mut self, id: String, kind: String, status: Option<i32>) {
        let sequence = self.next_tombstone;
        self.next_tombstone = self.next_tombstone.wrapping_add(1);
        self.tombstones.insert(
            id,
            Tombstone {
                kind,
                status,
                sequence,
            },
        );
        if self.tombstones.len() > 1024 {
            let mut sequences: Vec<_> = self
                .tombstones
                .values()
                .map(|tombstone| tombstone.sequence)
                .collect();
            sequences.select_nth_unstable(255);
            let cutoff = sequences[255];
            let mut evicted = 0;
            self.tombstones.retain(|_, tombstone| {
                if evicted < 256 && tombstone.sequence <= cutoff {
                    evicted += 1;
                    false
                } else {
                    true
                }
            });
        }
    }
}

pub struct ServerState {
    root: PathBuf,
    inner: RwLock<Inner>,
    automations: Arc<RwLock<HashMap<String, crate::wire::AutomationInfo>>>,
    automation_inflight: Arc<AtomicUsize>,
    events: broadcast::Sender<Arc<Event>>,
    shutdown: Arc<Notify>,
    endpoint: String,
    token: String,
    scrollback: usize,
    started: chrono::DateTime<chrono::Utc>,
    clipboard: SharedClipboard,
    event_frames: Mutex<HashMap<u64, Frame>>,
    idle_timeout: Duration,
    idle_schedule: IdleSchedule,
}

struct IdleScheduleEntry {
    deadline: Instant,
    sequence: u64,
    generation: u64,
    pane: PaneId,
}

impl PartialEq for IdleScheduleEntry {
    fn eq(&self, other: &Self) -> bool {
        self.sequence == other.sequence
    }
}
impl Eq for IdleScheduleEntry {}
impl PartialOrd for IdleScheduleEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for IdleScheduleEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.sequence.cmp(&self.sequence))
    }
}

struct IdleSchedule {
    entries: Mutex<BinaryHeap<IdleScheduleEntry>>,
    next_sequence: AtomicU64,
    wake: Notify,
}

impl Default for IdleSchedule {
    fn default() -> Self {
        Self {
            entries: Mutex::new(BinaryHeap::new()),
            next_sequence: AtomicU64::new(0),
            wake: Notify::new(),
        }
    }
}

impl IdleSchedule {
    fn push(&self, deadline: Instant, generation: u64, pane: PaneId) {
        let sequence = self.next_sequence.fetch_add(1, Ordering::Relaxed);
        self.entries.lock().unwrap().push(IdleScheduleEntry {
            deadline,
            sequence,
            generation,
            pane,
        });
        self.wake.notify_one();
    }

    fn pop_due(&self, now: Instant) -> Vec<IdleScheduleEntry> {
        let mut entries = self.entries.lock().unwrap();
        let mut due = Vec::new();
        while entries.peek().is_some_and(|entry| entry.deadline <= now) {
            due.push(entries.pop().unwrap());
        }
        due
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.entries
            .lock()
            .unwrap()
            .peek()
            .map(|entry| entry.deadline)
    }
}

fn spawn_idle_monitor(state: &Arc<ServerState>) {
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let shutdown = Arc::clone(&state.shutdown);
        loop {
            let now = Instant::now();
            let due = state.idle_schedule.pop_due(now);
            if due.is_empty() {
                let wait = state
                    .idle_schedule
                    .next_deadline()
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_secs(3_600));
                let shutdown_notification = shutdown.notified();
                tokio::pin!(shutdown_notification);
                if tokio::select! {
                    () = tokio::time::sleep(wait) => false,
                    () = state.idle_schedule.wake.notified() => false,
                    () = &mut shutdown_notification => true,
                } {
                    break;
                }
                continue;
            }

            for entry in due {
                let pane = {
                    let inner = state.inner.read().unwrap();
                    inner.panes.get(&entry.pane).cloned()
                };
                let Some(pane) = pane else {
                    continue;
                };
                let (became_idle, reschedule) = {
                    let mut core = pane.core.lock().unwrap();
                    if core.output_generation != entry.generation {
                        let reschedule = matches!(core.status, PaneStatus::Running).then_some((
                            core.last_output_at + state.idle_timeout,
                            core.output_generation,
                        ));
                        (false, reschedule)
                    } else {
                        let became_idle = if !core.idle_reported
                            && pane_heuristic_idle(&core, state.idle_timeout)
                        {
                            core.idle_reported = true;
                            true
                        } else {
                            false
                        };
                        (
                            became_idle,
                            matches!(core.status, PaneStatus::Running)
                                .then_some((Instant::now() + state.idle_timeout, entry.generation)),
                        )
                    }
                };
                if let Some((deadline, generation)) = reschedule {
                    state
                        .idle_schedule
                        .push(deadline, generation, entry.pane.clone());
                }
                if became_idle {
                    update_pane_activity(&state, &pane);
                    let session = pane.session_id();
                    let window = window_for_pane(&state, &session, &pane.id);
                    state.event_for(
                        "pane_idle",
                        Some(&session),
                        window.as_ref(),
                        Some(&pane.id),
                        serde_json::json!({"idle_timeout_ms": state.idle_timeout.as_millis()}),
                    );
                }
            }
        }
    });
}

fn automations_file(root: &Path) -> PathBuf {
    root.join("automations.json")
}

fn load_automations(root: &Path) -> HashMap<String, crate::wire::AutomationInfo> {
    let Ok(bytes) = std::fs::read(automations_file(root)) else {
        return HashMap::new();
    };
    match serde_json::from_slice::<Vec<crate::wire::AutomationInfo>>(&bytes) {
        Ok(automations) => automations
            .into_iter()
            .map(|automation| (automation.id.clone(), automation))
            .collect(),
        Err(error) => {
            tracingless_eprintln(format_args!(
                "ignoring invalid mux automations file: {error}\n"
            ));
            HashMap::new()
        }
    }
}

fn configured_idle_timeout() -> Duration {
    Duration::from_millis(
        std::env::var("HYPERLATTICE_MUX_IDLE_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (100..=3_600_000).contains(value))
            .unwrap_or(30_000),
    )
}

impl ServerState {
    fn new(
        root: PathBuf,
        endpoint: String,
        token: String,
        scrollback: usize,
        started: chrono::DateTime<chrono::Utc>,
        idle_timeout: Duration,
    ) -> Self {
        let (events, _) = broadcast::channel(1024);
        let automations = load_automations(&root);
        Self {
            root,
            inner: RwLock::new(Inner {
                sessions: HashMap::new(),
                session_target_index: SessionTargetIndex::default(),
                panes: HashMap::new(),
                pane_target_index: PaneTargetIndex::default(),
                tombstones: HashMap::new(),
                next_tombstone: 0,
            }),
            automations: Arc::new(RwLock::new(automations)),
            automation_inflight: Arc::new(AtomicUsize::new(0)),
            events,
            shutdown: Arc::new(Notify::new()),
            endpoint,
            token,
            scrollback,
            started,
            clipboard: Arc::new(RwLock::new(None)),
            event_frames: Mutex::new(HashMap::new()),
            idle_schedule: IdleSchedule::default(),
            idle_timeout,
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
        if self.events.receiver_count() > 0
            && let Ok(frame) = wire::encode_event(&event)
        {
            let mut cache = self.event_frames.lock().unwrap();
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(event.sequence, frame);
        }
        let event = Arc::new(event);
        let _ = self.events.send(Arc::clone(&event));
        self.run_automations(&event);
    }

    fn persist_automations(&self) {
        let mut automations: Vec<_> = self.automations.read().unwrap().values().cloned().collect();
        automations.sort_by(|left, right| left.id.cmp(&right.id));
        let path = automations_file(&self.root);
        let tmp = self.root.join("automations.json.tmp");
        let Ok(bytes) = serde_json::to_vec_pretty(&automations) else {
            return;
        };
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

    fn automation_session_matches(&self, filter: &str, session: Option<&SessionId>) -> bool {
        session.is_some_and(|session| matches_id(session.as_str(), filter))
    }

    const MAX_AUTOMATION_EVENT_ENV_BYTES: usize = 32 * 1024;

    fn automation_event_json(event: &Event) -> String {
        let event_json = serde_json::to_string(event).unwrap_or_default();
        if event_json.len() <= Self::MAX_AUTOMATION_EVENT_ENV_BYTES {
            return event_json;
        }
        let records_omitted = event
            .data
            .get("records")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let mut compact = event.clone();
        compact.data = serde_json::json!({
            "truncated": true,
            "original_bytes": event_json.len(),
            "records_omitted": records_omitted,
        });
        serde_json::to_string(&compact).unwrap_or_default()
    }

    fn run_automations(&self, event: &Event) {
        struct AutomationMatch {
            id: String,
            once: bool,
            command: Vec<String>,
        }

        let matches: Vec<AutomationMatch> = self
            .automations
            .read()
            .unwrap()
            .values()
            .filter(|automation| {
                (automation.event == "*" || automation.event == event.kind)
                    && automation.session.as_ref().is_none_or(|filter| {
                        self.automation_session_matches(filter, event.session.as_ref())
                    })
            })
            .map(|automation| AutomationMatch {
                id: automation.id.clone(),
                once: automation.once,
                command: automation.command.clone(),
            })
            .collect();
        if matches.is_empty() {
            return;
        }
        let event_json: Arc<str> = Self::automation_event_json(event).into();
        let event_kind: Arc<str> = event.kind.as_str().into();
        let event_session: Option<Arc<str>> = event
            .session
            .as_ref()
            .map(|session| session.as_str().into());
        let event_window: Option<Arc<str>> =
            event.window.as_ref().map(|window| window.as_str().into());
        let event_pane: Option<Arc<str>> = event.pane.as_ref().map(|pane| pane.as_str().into());
        for automation in matches {
            let inflight = Arc::clone(&self.automation_inflight);
            if inflight.fetch_add(1, Ordering::Relaxed) >= MAX_AUTOMATION_PROCESSES {
                inflight.fetch_sub(1, Ordering::Relaxed);
                continue;
            }
            let mut removed_once = false;
            {
                let mut stored_automations = self.automations.write().unwrap();
                if automation.once {
                    stored_automations.remove(&automation.id);
                    removed_once = true;
                } else if let Some(stored) = stored_automations.get_mut(&automation.id) {
                    stored.runs += 1;
                }
            }
            if removed_once {
                self.persist_automations();
            }
            let guard = AutomationInflightGuard(inflight);
            let automation_id = automation.id.clone();
            let automations = Arc::clone(&self.automations);
            let event_json = Arc::clone(&event_json);
            let event_kind = Arc::clone(&event_kind);
            let event_session = event_session.clone();
            let event_window = event_window.clone();
            let event_pane = event_pane.clone();
            std::thread::spawn(move || {
                let _guard = guard;
                let Some((program, args)) = automation.command.split_first() else {
                    return;
                };
                let mut command = std::process::Command::new(program);
                command.args(args);
                command.env("HL_MUX_EVENT_JSON", event_json.as_ref());
                command.env("HL_MUX_EVENT_KIND", event_kind.as_ref());
                command.env("HL_MUX_AUTOMATION_ID", &automation_id);
                if let Some(session) = event_session {
                    command.env("HL_MUX_SESSION", session.as_ref());
                }
                if let Some(window) = event_window {
                    command.env("HL_MUX_WINDOW", window.as_ref());
                }
                if let Some(pane) = event_pane {
                    command.env("HL_MUX_PANE", pane.as_ref());
                }
                let result = command.spawn().and_then(|mut child| child.wait());
                if let Some(stored) = automations.write().unwrap().get_mut(&automation_id) {
                    match result {
                        Ok(status) => {
                            stored.last_exit_status = status.code();
                            stored.last_error = None;
                        }
                        Err(error) => {
                            stored.last_error = Some(error.to_string());
                        }
                    }
                }
            });
        }
    }

    fn status(&self) -> ServerStatus {
        let inner = self.inner.read().unwrap();
        ServerStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities: vec![
                "pane_scrollback".into(),
                "program_status".into(),
                "pane_status_fanin".into(),
                "pane_activity_events".into(),
            ],
            pid: std::process::id(),
            endpoint: self.endpoint.clone(),
            sessions: inner.sessions.len(),
            panes: inner.panes.len(),
            memory_bytes: rss_bytes(),
            started: self.started,
        }
    }
}

fn rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let value = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?;
        value.checked_mul(1024)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

async fn handle_connection(stream: TcpStream, state: Arc<ServerState>) -> Result<()> {
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = tokio::io::split(stream);
    const MAX_HELLO_FRAME: usize = 16 * 1024;
    let hello_frame = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        wire::read_frame_with_limit(&mut reader, MAX_HELLO_FRAME),
    )
    .await
    .map_err(|_| eyre!("mux client hello timed out"))??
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
                    let handle = {
                        let inner = state.inner.read().unwrap();
                        inner.panes.get(pane).cloned()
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
        Request::ListPaneActivities { session } => {
            list_pane_activities(&state, session).map(Response::PaneActivities)
        }
        Request::PaneCwd { pane, session } => {
            pane_cwd(&state, pane, session).map(Response::PaneCwd)
        }
        Request::ClosePanes { targets, session } => {
            close_panes(&state, &targets, session)?;
            Ok(Response::Done)
        }
        Request::MovePane {
            pane,
            session,
            window,
            direction,
            ratio,
            new_window,
            focus,
        } => move_pane(
            &state, &pane, session, window, direction, ratio, new_window, focus,
        )
        .map(Response::CreatedPane),
        Request::CloseWindow { target, session } => {
            close_window(&state, &target, session)?;
            Ok(Response::Done)
        }
        Request::SetWindowLayout {
            target,
            session,
            layout,
            main_ratio,
        } => {
            set_window_layout(&state, target.as_deref(), session, layout, main_ratio)?;
            Ok(Response::Done)
        }
        Request::MoveWindow {
            target,
            session,
            position,
        } => {
            move_window(&state, &target, session, position)?;
            Ok(Response::Done)
        }
        Request::SetPaneInputLock {
            pane,
            session,
            locked,
        } => {
            let pane = resolve_pane(&state, pane.as_deref(), session.as_deref())?;
            pane.input_locked.store(locked, Ordering::Relaxed);
            pane.dirty.fetch_add(1, Ordering::Relaxed);
            state.event_for(
                if locked {
                    "pane_input_locked"
                } else {
                    "pane_input_unlocked"
                },
                Some(&pane.session_id()),
                None,
                Some(&pane.id),
                serde_json::Value::Null,
            );
            Ok(Response::Done)
        }
        Request::Input {
            pane,
            session,
            data_base64,
        } => {
            let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64)?;
            let pane = resolve_pane(&state, Some(&pane), session.as_deref())?;
            pane.write_input(bytes::Bytes::from(bytes))?;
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
        Request::SwapPanes { first, second } => {
            swap_panes(&state, &first, &second)?;
            Ok(Response::Done)
        }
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
        Request::ApplyLayout {
            session,
            window,
            preset,
        } => {
            apply_layout(&state, session, window, preset)?;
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
        Request::Rename {
            target,
            session,
            kind,
            label,
        } => rename_target(&state, &target, session.as_deref(), kind.as_deref(), label)
            .map(Response::Renamed),
        Request::SubscribeEvents {
            session,
            all,
            kinds,
        } => {
            subscribe_events(state, session, all, kinds, outgoing)?;
            Ok(Response::EventsSubscribed)
        }
        Request::AutomationAdd {
            name,
            event,
            session,
            once,
            command,
        } => {
            if name.trim().is_empty() {
                bail!("automation name cannot be empty");
            }
            if event.trim().is_empty() {
                bail!("automation event cannot be empty");
            }
            if command.is_empty() {
                bail!("automation command cannot be empty");
            }
            let session = session
                .map(|target| {
                    resolve_session(&state, Some(&target)).map(|session| session.to_string())
                })
                .transpose()?;
            let info = crate::wire::AutomationInfo {
                id: format!("automation:{}", Uuid::new_v4()),
                name,
                event,
                session,
                once,
                command,
                runs: 0,
                last_exit_status: None,
                last_error: None,
            };
            state
                .automations
                .write()
                .unwrap()
                .insert(info.id.clone(), info.clone());
            state.persist_automations();
            Ok(Response::Automation(info))
        }
        Request::AutomationList => {
            let mut automations: Vec<_> = state
                .automations
                .read()
                .unwrap()
                .values()
                .cloned()
                .collect();
            automations.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
            Ok(Response::Automations(automations))
        }
        Request::AutomationRemove { targets } => {
            if targets.is_empty() {
                bail!("pass at least one automation id or name");
            }
            let mut automations = state.automations.write().unwrap();
            for target in targets {
                let matches: Vec<String> = automations
                    .values()
                    .filter(|automation| {
                        automation.id == target
                            || automation.name == target
                            || automation.id.ends_with(&target)
                    })
                    .map(|automation| automation.id.clone())
                    .collect();
                match matches.len() {
                    0 => bail!("automation not found: {target}"),
                    1 => {
                        automations.remove(&matches[0]);
                    }
                    _ => bail!("automation target is ambiguous: {target}"),
                }
            }
            drop(automations);
            state.persist_automations();
            Ok(Response::Done)
        }
        Request::SetClipboard {
            selection,
            data_base64,
        } => {
            set_clipboard(&state, &selection, &data_base64)?;
            Ok(Response::Done)
        }
        Request::GetClipboard { selection } => get_clipboard(&state, selection.as_deref()),
        Request::ClearClipboard => {
            let existed = state.clipboard.write().unwrap().take().is_some();
            if existed {
                state.event_for("clipboard_cleared", None, None, None, serde_json::json!({}));
            }
            Ok(Response::Done)
        }
    }
}

fn valid_clipboard_selection(selection: &str) -> bool {
    !selection.is_empty()
        && selection.len() <= 16
        && selection
            .bytes()
            .all(|byte| b"cpqs01234567".contains(&byte))
}

fn set_clipboard(state: &Arc<ServerState>, selection: &str, data_base64: &str) -> Result<()> {
    if !valid_clipboard_selection(selection) {
        bail!("clipboard selection must use only c, p, q, s, or digits 0 through 7");
    }
    if data_base64.len() > wire::clipboard_encoded_len(MAX_CLIPBOARD_BYTES) {
        bail!("clipboard payload exceeds {MAX_CLIPBOARD_BYTES} bytes");
    }
    let decoded_len = wire::clipboard_decoded_len(data_base64)
        .ok_or_else(|| eyre!("clipboard payload is not padded base64"))?;
    if decoded_len > MAX_CLIPBOARD_BYTES {
        bail!("clipboard payload exceeds {MAX_CLIPBOARD_BYTES} bytes");
    }
    let data = clipboard_data(selection.to_owned(), data_base64)?;
    let byte_len = data.byte_len;
    *state.clipboard.write().unwrap() = Some(data);
    state.event_for(
        "clipboard_changed",
        None,
        None,
        None,
        serde_json::json!({"selection": selection, "byte_len": byte_len}),
    );
    Ok(())
}

fn get_clipboard(state: &Arc<ServerState>, selection: Option<&str>) -> Result<Response> {
    if let Some(selection) = selection
        && !valid_clipboard_selection(selection)
    {
        bail!("clipboard selection must use only c, p, q, s, or digits 0 through 7");
    }
    let clipboard = state.clipboard.read().unwrap().clone();
    let Some(clipboard) = clipboard else {
        bail!("the shared multiplexor clipboard is empty");
    };
    Ok(Response::Clipboard(ClipboardContents {
        selection: clipboard.selection,
        bytes_base64: clipboard.encoded.to_string(),
        byte_len: clipboard.byte_len,
        updated_at: clipboard.updated_at,
    }))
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
    let pid = child.process_id();
    let killer = child.clone_killer();
    let (input, input_rx) = std::sync::mpsc::sync_channel::<bytes::Bytes>(64);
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
        pid,
        argv: spawn.argv.clone(),
        core: Arc::new(Mutex::new(PaneCore {
            parser: vt100::Parser::new_with_callbacks(
                rows,
                cols,
                spawn.scrollback.unwrap_or(state.scrollback),
                PaneCallbacks::new(Arc::clone(&state.clipboard)),
            ),
            status: PaneStatus::Running,
            rows,
            cols,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
            last_output_at: Instant::now(),
            output_generation: 0,
            idle_reported: false,
            last_activity: crate::model::PaneActivity::Running,
            pending_activity_events: Vec::new(),
        })),
        input: Mutex::new(Some(input.clone())),
        master: Mutex::new(Some(pty.master)),
        killer: Mutex::new(Some(killer)),
        input_locked: AtomicBool::new(false),
        dirty: Arc::new(AtomicU64::new(1)),
        idle_timeout: state.idle_timeout,
        activity_events_ready: AtomicBool::new(false),
        activity_publish_lock: Mutex::new(()),
    });
    state
        .idle_schedule
        .push(Instant::now() + state.idle_timeout, 0, handle.id.clone());
    let read_core = Arc::clone(&handle.core);
    let read_input = input.clone();
    let read_dirty = Arc::clone(&handle.dirty);
    let pane_for_read = id.clone();
    let handle_for_read = Arc::clone(&handle);
    let state_for_read = Arc::clone(state);
    std::thread::spawn(move || {
        let dirty = read_dirty;
        let mut bytes = vec![0_u8; 4 * 1024];
        loop {
            let count = match reader.read(&mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let (replies, title, resize, clipboard_copy, program_records) = {
                let mut core = read_core.lock().unwrap();
                core.parser.process(&bytes[..count]);
                core.output_bytes += count as u64;
                core.last_output_at = Instant::now();
                core.output_generation = core.output_generation.wrapping_add(1);
                core.idle_reported = false;
                let callbacks = core.parser.callbacks_mut();
                let mut replies = std::mem::take(&mut callbacks.reply_chunks);
                if !callbacks.replies.is_empty() {
                    replies.push(bytes::Bytes::from(std::mem::take(&mut callbacks.replies)));
                }
                let title = callbacks.title.take();
                let resize = callbacks.resize.take();
                let clipboard_copy = callbacks.copied.take();
                let program_records = take_program_status_change(&mut core);
                if let Some(title_update) = &title {
                    core.title = title_update
                        .as_ref()
                        .map(|title_bytes| String::from_utf8_lossy(title_bytes).into_owned());
                }
                (replies, title, resize, clipboard_copy, program_records)
            };
            for reply in replies {
                let _ = read_input.send(reply);
            }
            if let Some((rows, cols)) = resize {
                let mut core = read_core.lock().unwrap();
                core.rows = rows;
                core.cols = cols;
                core.parser.screen_mut().set_size(rows, cols);
            }
            let activity_records = program_records
                .as_ref()
                .map(|change| change.activity_records.as_slice())
                .unwrap_or(&[]);
            update_pane_activity_with_records(&state_for_read, &handle_for_read, activity_records);
            dirty.fetch_add(1, Ordering::Relaxed);
            if let Some(change) = program_records {
                let session_id = handle_for_read.session_id();
                let window = window_for_pane(&state_for_read, &session_id, &pane_for_read);
                state_for_read.event_for(
                    "program_status_changed",
                    Some(&session_id),
                    window.as_ref(),
                    Some(&pane_for_read),
                    serde_json::json!({"records": change.records, "reports": change.reports}),
                );
            }
            if let Some(title) = title {
                let session_id = handle_for_read.session_id();
                let window = window_for_pane(&state_for_read, &session_id, &pane_for_read);
                state_for_read.event_for(
                    "pane_title_changed",
                    Some(&session_id),
                    window.as_ref(),
                    Some(&pane_for_read),
                    serde_json::json!({"title": title.as_ref().map(|bytes| String::from_utf8_lossy(bytes).into_owned())}),
                );
            }
            if let Some((selection, byte_len)) = clipboard_copy {
                let session_id = handle_for_read.session_id();
                let window = window_for_pane(&state_for_read, &session_id, &pane_for_read);
                state_for_read.event_for(
                    "clipboard_changed",
                    Some(&session_id),
                    window.as_ref(),
                    Some(&pane_for_read),
                    serde_json::json!({"selection": selection, "byte_len": byte_len}),
                );
            }
        }
        let program_records = {
            let mut core = read_core.lock().unwrap();
            core.parser
                .callbacks_mut()
                .clear_transient_program_records();
            take_program_status_change(&mut core)
        };
        let activity_records = program_records
            .as_ref()
            .map(|change| change.activity_records.clone())
            .unwrap_or_default();
        if let Some(change) = program_records {
            let session_id = handle_for_read.session_id();
            let window = window_for_pane(&state_for_read, &session_id, &pane_for_read);
            state_for_read.event_for(
                "program_status_changed",
                Some(&session_id),
                window.as_ref(),
                Some(&pane_for_read),
                serde_json::json!({"records": change.records, "reports": change.reports}),
            );
        }
        update_pane_activity_with_records(&state_for_read, &handle_for_read, &activity_records);
    });
    let exit_core = Arc::clone(&handle.core);
    let exit_dirty = Arc::clone(&handle.dirty);
    let exit_pane = id.clone();
    let exit_handle = Arc::clone(&handle);
    let exit_state = Arc::clone(state);
    let keep_open = spawn.keep_open;
    std::thread::spawn(move || {
        let status = child.wait();
        let code = status.map(|status| status.exit_code() as i32).unwrap_or(1);
        let program_records = {
            let mut core = exit_core.lock().unwrap();
            if matches!(core.status, PaneStatus::Running) {
                core.status = PaneStatus::Exited(code);
            }
            core.parser
                .callbacks_mut()
                .clear_transient_program_records();
            take_program_status_change(&mut core)
        };
        exit_dirty.fetch_add(1, Ordering::Relaxed);
        let exit_session = exit_handle.session_id();
        let window = window_for_pane(&exit_state, &exit_session, &exit_pane);
        let activity_records = program_records
            .as_ref()
            .map(|change| change.activity_records.clone())
            .unwrap_or_default();
        if let Some(change) = program_records {
            exit_state.event_for(
                "program_status_changed",
                Some(&exit_session),
                window.as_ref(),
                Some(&exit_pane),
                serde_json::json!({"records": change.records, "reports": change.reports}),
            );
        }
        update_pane_activity_with_records(&exit_state, &exit_handle, &activity_records);
        exit_state.event_for(
            "pane_exited",
            Some(&exit_handle.session_id()),
            window.as_ref(),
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
    let pane = spawn_process(state, &session_id, &spawn, DEFAULT_ROWS, DEFAULT_COLS)?;
    let pane_id = pane.id.clone();
    let window = Window {
        id: window_id.clone(),
        label: window_label,
        layout: Layout::Pane(pane_id.clone()),
        focused: pane_id.clone(),
        previous_focused: None,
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
        inner.index_pane(&pane);
        inner.index_session(&session);
        inner.panes.insert(pane_id.clone(), Arc::clone(&pane));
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
    pane.activity_events_ready.store(true, Ordering::Relaxed);
    publish_pane_activity_events(state, &pane, Some(&window_id));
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

fn starts_with_ignoring_hyphens(value: &str, target: &str) -> bool {
    let mut expected = target.chars();
    for actual in value.chars().filter(|ch| *ch != '-') {
        match expected.next() {
            Some(ch) if ch == actual => {}
            None => return true,
            _ => return false,
        }
    }
    expected.next().is_none()
}

fn matches_id(id: &str, target: &str) -> bool {
    id == target
        || id.ends_with(target)
        || id
            .split_once(':')
            .is_some_and(|(_, suffix)| starts_with_ignoring_hyphens(suffix, target))
}

fn indexed_session_matches(inner: &Inner, target: &str) -> Option<Vec<SessionId>> {
    if target.len() != 6 {
        return None;
    }
    let mut ids = Vec::new();
    if let Some(matches) = inner.session_target_index.get(target) {
        for id in matches {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    Some(
        ids.into_iter()
            .filter(|id| inner.sessions.contains_key(id))
            .collect(),
    )
}

fn resolve_session(state: &Arc<ServerState>, target: Option<&str>) -> Result<SessionId> {
    let inner = state.inner.read().unwrap();
    if let Some(target) = target {
        if let Some(session) = inner.sessions.get(target) {
            return Ok(session.id.clone());
        }
        let matches: Vec<_> = if let Some(indexed) = indexed_session_matches(&inner, target) {
            indexed
        } else {
            inner
                .sessions
                .values()
                .filter(|session| {
                    session.id.as_str() == target
                        || session.label.as_deref() == Some(target)
                        || matches_id(session.id.as_str(), target)
                })
                .map(|session| session.id.clone())
                .collect()
        };
        return match matches.len() {
            0 => Err(eyre!("session not found: {target}")),
            1 => Ok(matches[0].clone()),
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

fn indexed_pane_matches(inner: &Inner, target: &str) -> Option<Vec<Arc<PaneHandle>>> {
    if target.len() != 6 {
        return None;
    }
    let mut ids = Vec::new();
    if let Some(matches) = inner.pane_target_index.get(target) {
        for id in matches {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    Some(
        ids.into_iter()
            .filter_map(|id| inner.panes.get(&id).cloned())
            .collect(),
    )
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
    if let Some(pane) = inner.panes.get(target)
        && session_filter
            .as_ref()
            .is_none_or(|session| pane.session_id() == *session)
    {
        return Ok(pane.clone());
    }
    let matches: Vec<_> = if let Some(indexed) = indexed_pane_matches(&inner, target) {
        indexed
            .into_iter()
            .filter(|pane| {
                session_filter
                    .as_ref()
                    .is_none_or(|session| pane.session_id() == *session)
            })
            .collect()
    } else {
        inner
            .panes
            .values()
            .filter(|pane| {
                if let Some(session) = session_filter.as_ref()
                    && pane.session_id() != *session
                {
                    return false;
                }
                pane.id.as_str() == target
                    || pane.label.read().unwrap().as_deref() == Some(target)
                    || matches_id(pane.id.as_str(), target)
            })
            .cloned()
            .collect()
    };
    match matches.len() {
        0 => Err(eyre!("pane not found: {target}")),
        1 => Ok(matches[0].clone()),
        _ => Err(eyre!("pane target is ambiguous: {target}")),
    }
}

fn swap_layout_panes(layout: &mut Layout, first: &PaneId, second: &PaneId) -> usize {
    match layout {
        Layout::Pane(id) if id == first => {
            *id = second.clone();
            1
        }
        Layout::Pane(id) if id == second => {
            *id = first.clone();
            1
        }
        Layout::Pane(_) => 0,
        Layout::Split {
            first: a,
            second: b,
            ..
        } => swap_layout_panes(a, first, second) + swap_layout_panes(b, first, second),
    }
}

fn swap_panes(state: &Arc<ServerState>, first_target: &str, second_target: &str) -> Result<()> {
    if first_target == second_target {
        bail!("choose two different panes to swap");
    }
    let first = resolve_pane(state, Some(first_target), None)?;
    let second = resolve_pane(state, Some(second_target), None)?;
    if first.id == second.id {
        bail!("choose two different panes to swap");
    }
    if first.session_id() != second.session_id() {
        bail!("choose panes in the same session");
    }
    let mut affected = Vec::new();
    {
        let mut inner = state.inner.write().unwrap();
        for id in [&first.id, &second.id] {
            if !inner.sessions.values().any(|session| {
                session
                    .windows
                    .iter()
                    .any(|window| window.layout.contains(id))
            }) {
                bail!("pane {id} is not present in a window layout");
            }
        }
        for (session_id, session) in &mut inner.sessions {
            let mut dirty = false;
            for window in &mut session.windows {
                if window.layout.contains(&first.id) || window.layout.contains(&second.id) {
                    swap_layout_panes(&mut window.layout, &first.id, &second.id);
                    affected.push((session_id.clone(), window.id.clone()));
                    dirty = true;
                }
            }
            if dirty {
                session.revision += 1;
            }
        }
    }
    for (session, window) in affected {
        resize_window_panes(state, &session, &window);
    }
    state.event_for(
        "panes_swapped",
        Some(&first.session_id()),
        None,
        Some(&first.id),
        serde_json::json!({"first": first.id, "second": second.id}),
    );
    Ok(())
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
            inner.remove_session(&id)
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
    let registration = (|| -> Result<(WindowId, u64)> {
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
                previous_focused: None,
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
                window.focus_pane(&pane_id);
                session.active_window = window_index;
            }
            window.id.clone()
        };
        session.revision += 1;
        let revision = session.revision;
        inner.index_pane(&pane);
        inner.panes.insert(pane_id.clone(), Arc::clone(&pane));
        Ok((window_id, revision))
    })();
    let (window_id, revision) = match registration {
        Ok(registration) => registration,
        Err(error) => {
            pane.close();
            return Err(error);
        }
    };
    resize_window_panes(state, &session_id, &window_id);
    state.event_for(
        "pane_created",
        Some(&session_id),
        Some(&window_id),
        Some(&pane_id),
        serde_json::Value::Null,
    );
    pane.activity_events_ready.store(true, Ordering::Relaxed);
    publish_pane_activity_events(state, &pane, Some(&window_id));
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

type PanePlacement = (Arc<PaneHandle>, SessionId, Option<WindowId>);

fn list_pane_handles(
    state: &Arc<ServerState>,
    session_target: Option<String>,
) -> Result<Vec<PanePlacement>> {
    let needs_session = session_target.is_some() || state.inner.read().unwrap().sessions.len() == 1;
    let session_id = if needs_session {
        Some(resolve_session(state, session_target.as_deref())?)
    } else {
        None
    };
    let inner = state.inner.read().unwrap();
    let mut out = Vec::new();
    for pane in inner.panes.values() {
        let pane_session = pane.session_id();
        if session_id.as_ref().is_some_and(|id| pane_session != *id) {
            continue;
        }
        let window = inner
            .sessions
            .get(&pane_session)
            .and_then(|session| {
                session
                    .windows
                    .iter()
                    .find(|window| window.layout.contains(&pane.id))
            })
            .map(|window| window.id.clone());
        out.push((Arc::clone(pane), pane_session, window));
    }
    out.sort_by(|left, right| left.0.id.as_str().cmp(right.0.id.as_str()));
    Ok(out)
}

fn list_panes(state: &Arc<ServerState>, session_target: Option<String>) -> Result<Vec<PaneInfo>> {
    Ok(list_pane_handles(state, session_target)?
        .into_iter()
        .map(|(pane, session, window)| pane.info_with_session(session, window))
        .collect())
}

fn list_pane_activities(
    state: &Arc<ServerState>,
    session_target: Option<String>,
) -> Result<Vec<PaneActivityInfo>> {
    Ok(list_pane_handles(state, session_target)?
        .into_iter()
        .map(|(pane, session, window)| pane.activity_info_with_session(session, window))
        .collect())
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
        .get(&pane.session_id())
        .and_then(|session| {
            session
                .windows
                .iter()
                .find(|window| window.layout.contains(&pane.id))
        })
        .map(|window| window.id.clone());
    Ok(pane.info(window))
}

fn process_cwd(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|path| path.display().to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

fn pane_cwd(
    state: &Arc<ServerState>,
    target: Option<String>,
    session: Option<String>,
) -> Result<PaneCwdResult> {
    let pane = resolve_pane(state, target.as_deref(), session.as_deref())?;
    let running = matches!(pane.core.lock().unwrap().status, PaneStatus::Running);
    if running
        && let Some(pid) = pane.pid
        && let Some(cwd) = process_cwd(pid)
    {
        return Ok(PaneCwdResult {
            pane: pane.id.clone(),
            cwd,
            pid: Some(pid),
            live: true,
        });
    }
    if let Some(cwd) = pane.cwd.clone() {
        return Ok(PaneCwdResult {
            pane: pane.id.clone(),
            cwd,
            pid: pane.pid,
            live: false,
        });
    }
    bail!("pane working directory is unavailable")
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

fn remove_pane_from_session(session: &mut Session, pane_id: &PaneId) -> Result<WindowId> {
    let window_index = session
        .windows
        .iter()
        .position(|window| window.layout.contains(pane_id))
        .ok_or_else(|| eyre!("pane is not placed in a window"))?;
    let window_id = session.windows[window_index].id.clone();
    let was_root =
        matches!(&session.windows[window_index].layout, Layout::Pane(id) if id == pane_id);
    if was_root {
        session.windows.remove(window_index);
        if session.windows.is_empty() {
            session.active_window = 0;
        } else if session.active_window > window_index {
            session.active_window -= 1;
        } else if session.active_window == window_index {
            session.active_window = window_index.min(session.windows.len() - 1);
        }
    } else {
        let window = &mut session.windows[window_index];
        window.layout.remove(pane_id);
        if window.focused == *pane_id {
            window.focused = window
                .layout
                .first_pane()
                .ok_or_else(|| eyre!("window has no remaining panes"))?;
        }
        if window.zoomed.as_ref() == Some(pane_id) {
            window.zoomed = None;
        }
    }
    session.revision += 1;
    Ok(window_id)
}

fn insert_pane_into_session(
    session: &mut Session,
    pane_id: PaneId,
    target_window: Option<&WindowId>,
    direction: SplitDirection,
    ratio: u8,
    focus: bool,
) -> Result<WindowId> {
    let window_index = if let Some(target_window) = target_window {
        session
            .windows
            .iter()
            .position(|window| window.id == *target_window)
            .ok_or_else(|| eyre!("target window not found"))?
    } else {
        session.windows.push(Window {
            id: WindowId::new(),
            label: None,
            layout: Layout::Pane(pane_id.clone()),
            focused: pane_id.clone(),
            previous_focused: None,
            zoomed: None,
        });
        session.windows.len() - 1
    };
    let window = &mut session.windows[window_index];
    if target_window.is_some()
        && !window
            .layout
            .split(&window.focused.clone(), pane_id.clone(), direction, ratio)
    {
        bail!("target window does not have a split anchor");
    }
    if focus {
        window.focused = pane_id;
        session.active_window = window_index;
    }
    let window_id = window.id.clone();
    session.revision += 1;
    Ok(window_id)
}

#[allow(clippy::too_many_arguments)]
fn move_pane(
    state: &Arc<ServerState>,
    pane_target: &str,
    session_target: Option<String>,
    window_target: Option<String>,
    direction: Option<SplitDirection>,
    ratio: u8,
    new_window: bool,
    focus: bool,
) -> Result<CreatedPane> {
    if !(1..=99).contains(&ratio) {
        bail!("--ratio must be between 1 and 99");
    }
    let pane = resolve_pane(state, Some(pane_target), None)?;
    let pane_id = pane.id.clone();
    let source_session_id = pane.session_id();
    let target_session_id = match session_target.as_deref() {
        Some(target) => resolve_session(state, Some(target))?,
        None => source_session_id.clone(),
    };
    let direction = direction.unwrap_or(SplitDirection::Right);

    let (source_window_id, target_session, source_empty, created_window) = {
        let mut inner = state.inner.write().unwrap();
        let source_session = inner
            .sessions
            .get(&source_session_id)
            .cloned()
            .ok_or_else(|| eyre!("source session not found"))?;
        let target_session = if target_session_id == source_session_id {
            source_session.clone()
        } else {
            inner
                .sessions
                .get(&target_session_id)
                .cloned()
                .ok_or_else(|| eyre!("target session not found"))?
        };
        let source_window_id = source_session
            .windows
            .iter()
            .find(|window| window.layout.contains(&pane_id))
            .map(|window| window.id.clone())
            .ok_or_else(|| eyre!("pane is not placed in a window"))?;
        let target_window_id = if new_window || target_session.windows.is_empty() {
            None
        } else {
            let index = resolve_window_in(&target_session, window_target.as_deref())?;
            let id = target_session.windows[index].id.clone();
            if target_session_id == source_session_id && id == source_window_id {
                bail!("choose --new-window or a different target window");
            }
            Some(id)
        };

        let mut source_session = source_session;
        let mut target_session = target_session;
        if target_session_id == source_session_id {
            remove_pane_from_session(&mut target_session, &pane_id)?;
            insert_pane_into_session(
                &mut target_session,
                pane_id.clone(),
                target_window_id.as_ref(),
                direction,
                ratio,
                focus,
            )?;
        } else {
            remove_pane_from_session(&mut source_session, &pane_id)?;
            insert_pane_into_session(
                &mut target_session,
                pane_id.clone(),
                target_window_id.as_ref(),
                direction,
                ratio,
                focus,
            )?;
        }
        let source_empty = source_session.windows.is_empty();
        if target_session_id == source_session_id {
            inner
                .sessions
                .insert(target_session_id.clone(), target_session.clone());
        } else {
            if source_empty {
                inner.remove_session(&source_session_id);
            } else {
                inner
                    .sessions
                    .insert(source_session_id.clone(), source_session.clone());
            }
            inner
                .sessions
                .insert(target_session_id.clone(), target_session.clone());
        }
        *pane.session.write().unwrap() = target_session_id.clone();
        (
            source_window_id,
            target_session,
            source_empty,
            target_window_id.is_none(),
        )
    };

    resize_window_panes(state, &source_session_id, &source_window_id);
    let target_window_id = target_session
        .windows
        .iter()
        .find(|window| window.layout.contains(&pane_id))
        .map(|window| window.id.clone())
        .ok_or_else(|| eyre!("moved pane is not placed in a window"))?;
    resize_window_panes(state, &target_session_id, &target_window_id);
    if source_empty && target_session_id != source_session_id {
        state.event_for(
            "session_destroyed",
            Some(&source_session_id),
            None,
            None,
            serde_json::Value::Null,
        );
    }
    state.event_for(
        "pane_moved",
        Some(&target_session_id),
        Some(&target_window_id),
        Some(&pane_id),
        serde_json::json!({
            "from_session": source_session_id,
            "from_window": source_window_id,
            "new_window": created_window,
        }),
    );
    Ok(CreatedPane {
        session_id: target_session_id,
        window_id: target_window_id,
        pane_ids: vec![pane_id],
        revision: target_session.revision,
    })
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

fn move_window(
    state: &Arc<ServerState>,
    target: &str,
    session_target: Option<String>,
    position: usize,
) -> Result<()> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let (window_id, from, to) = {
        let mut inner = state.inner.write().unwrap();
        let session = inner
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        if session.windows.is_empty() {
            bail!("session has no windows");
        }
        if !(1..=session.windows.len()).contains(&position) {
            bail!("position must be between 1 and {}", session.windows.len());
        }
        let from = resolve_window_in(session, Some(target))?;
        let to = position - 1;
        if from == to {
            return Ok(());
        }
        let active_id = session
            .windows
            .get(session.active_window)
            .map(|window| window.id.clone());
        let window = session.windows.remove(from);
        let window_id = window.id.clone();
        session.windows.insert(to, window);
        if let Some(active_id) = active_id {
            session.active_window = session
                .windows
                .iter()
                .position(|window| window.id == active_id)
                .unwrap_or_else(|| to.min(session.windows.len() - 1));
        }
        session.revision += 1;
        (window_id, from, to)
    };
    state.event_for(
        "window_moved",
        Some(&session_id),
        Some(&window_id),
        None,
        serde_json::json!({
            "from": from + 1,
            "to": to + 1,
        }),
    );
    Ok(())
}

fn even_window_layout(panes: &[PaneId], axis: SplitAxis) -> Layout {
    if panes.len() == 1 {
        return Layout::Pane(panes[0].clone());
    }
    let ratio = (100 / panes.len()).clamp(1, 99) as u8;
    Layout::Split {
        axis,
        ratio,
        first: Box::new(Layout::Pane(panes[0].clone())),
        second: Box::new(even_window_layout(&panes[1..], axis)),
    }
}

fn tiled_layout(panes: &[PaneId], axis: SplitAxis) -> Layout {
    if panes.len() == 1 {
        return Layout::Pane(panes[0].clone());
    }
    let first_count = panes.len().div_ceil(2);
    let ratio = ((first_count * 100) / panes.len()).clamp(1, 99) as u8;
    let next_axis = match axis {
        SplitAxis::Horizontal => SplitAxis::Vertical,
        SplitAxis::Vertical => SplitAxis::Horizontal,
    };
    Layout::Split {
        axis,
        ratio,
        first: Box::new(tiled_layout(&panes[..first_count], next_axis)),
        second: Box::new(tiled_layout(&panes[first_count..], next_axis)),
    }
}

fn preset_layout(
    panes: &[PaneId],
    focused: &PaneId,
    preset: WindowLayoutPreset,
    main_ratio: u8,
) -> Layout {
    if panes.len() == 1 {
        return Layout::Pane(panes[0].clone());
    }
    match preset {
        WindowLayoutPreset::Columns => even_window_layout(panes, SplitAxis::Horizontal),
        WindowLayoutPreset::Rows => even_window_layout(panes, SplitAxis::Vertical),
        WindowLayoutPreset::Tiled => tiled_layout(panes, SplitAxis::Horizontal),
        WindowLayoutPreset::MainLeft | WindowLayoutPreset::MainTop => {
            let mut ordered = Vec::with_capacity(panes.len());
            ordered.push(focused.clone());
            ordered.extend(panes.iter().filter(|pane| *pane != focused).cloned());
            let (axis, rest_axis) = if preset == WindowLayoutPreset::MainLeft {
                (SplitAxis::Horizontal, SplitAxis::Vertical)
            } else {
                (SplitAxis::Vertical, SplitAxis::Horizontal)
            };
            Layout::Split {
                axis,
                ratio: main_ratio,
                first: Box::new(Layout::Pane(focused.clone())),
                second: Box::new(even_window_layout(&ordered[1..], rest_axis)),
            }
        }
    }
}

fn set_window_layout(
    state: &Arc<ServerState>,
    target: Option<&str>,
    session_target: Option<String>,
    preset: WindowLayoutPreset,
    main_ratio: u8,
) -> Result<()> {
    if !(1..=99).contains(&main_ratio) {
        bail!("--main-ratio must be between 1 and 99");
    }
    let session_id = resolve_session(state, session_target.as_deref())?;
    let window_id = {
        let mut inner = state.inner.write().unwrap();
        let session = inner
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let index = resolve_window_in(session, target)?;
        let window = &mut session.windows[index];
        let panes = window.layout.pane_ids();
        window.layout = preset_layout(&panes, &window.focused, preset, main_ratio);
        session.revision += 1;
        window.id.clone()
    };
    resize_window_panes(state, &session_id, &window_id);
    state.event_for(
        "window_layout_changed",
        Some(&session_id),
        Some(&window_id),
        None,
        serde_json::json!({
            "layout": preset,
            "main_ratio": main_ratio,
        }),
    );
    Ok(())
}

fn close_pane_by_id(state: &Arc<ServerState>, pane_id: &PaneId, explicit: bool) {
    let handle = {
        let inner = state.inner.read().unwrap();
        inner.panes.get(pane_id).cloned()
    };
    let Some(handle) = handle else { return };
    let mut exit_status = None;
    let (session_id, window_id, window_closed) = {
        let mut inner = state.inner.write().unwrap();
        let session_id = handle.session_id();
        let mut window_id = None;
        let mut close_session = false;
        let mut window_closed = false;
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
                        if window.previous_focused.as_ref() == Some(pane_id) {
                            window.previous_focused = None;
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
                window_closed = true;
                if session.active_window >= session.windows.len() {
                    session.active_window = session.windows.len().saturating_sub(1);
                }
            }
            session.revision += 1;
            close_session = session.windows.is_empty();
            if close_session {
                inner.remove_session(&session_id);
            }
        }
        let removed = inner.panes.remove(pane_id);
        if let Some(removed) = removed {
            inner.unindex_pane(&removed);
            let status = removed.core.lock().unwrap().status.clone();
            let code = match status {
                PaneStatus::Exited(code) => Some(code),
                _ => None,
            };
            exit_status = code;
            inner.insert_tombstone(pane_id.as_str().to_owned(), "pane".into(), code);
        }
        if close_session {
            state.event_for(
                "session_destroyed",
                Some(&session_id),
                None,
                None,
                serde_json::json!({"exit_status": exit_status}),
            );
        }
        (session_id, window_id, window_closed)
    };
    if let Some(window_id) = window_id.as_ref() {
        resize_window_panes(state, &session_id, window_id);
    }
    handle.close();
    update_pane_activity_in_window(state, &handle, window_id.as_ref());
    state.event_for(
        if explicit {
            "pane_closed"
        } else {
            "pane_exited"
        },
        Some(&session_id),
        window_id.as_ref(),
        Some(pane_id),
        serde_json::json!({"exit_status": exit_status}),
    );
    if window_closed {
        state.event_for(
            "window_closed",
            Some(&session_id),
            window_id.as_ref(),
            None,
            serde_json::json!({"exit_status": exit_status}),
        );
    }
}

fn resolve_pane_with_window(
    state: &Arc<ServerState>,
    pane: Option<&str>,
    session_target: Option<&str>,
    window_target: Option<&str>,
) -> Result<Arc<PaneHandle>> {
    let Some(window_target) = window_target else {
        return resolve_pane(state, pane, session_target);
    };
    let session_id = resolve_session(state, session_target)?;
    if pane.is_none() {
        let inner = state.inner.read().unwrap();
        let session = inner
            .sessions
            .get(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let window_index = resolve_window_in(session, Some(window_target))?;
        let window = &session.windows[window_index];
        return inner
            .panes
            .get(&window.focused)
            .cloned()
            .ok_or_else(|| eyre!("focused pane not found"));
    }
    let pane = resolve_pane(state, pane, Some(session_id.as_str()))?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    let window_index = resolve_window_in(session, Some(window_target))?;
    if !session.windows[window_index].layout.contains(&pane.id) {
        bail!("pane is not in the selected window");
    }
    drop(inner);
    Ok(pane)
}

fn capture(
    state: &Arc<ServerState>,
    pane: Option<String>,
    session: Option<String>,
    window: Option<String>,
    format: CaptureFormat,
    trim: bool,
    unwrap: bool,
) -> Result<wire::CaptureResult> {
    let pane = resolve_pane_with_window(
        state,
        pane.as_deref(),
        session.as_deref(),
        window.as_deref(),
    )?;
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
        .get_mut(&pane.session_id())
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
    resize_window_panes(state, &pane.session_id(), &window_id);
    Ok(())
}

fn directional_pane(layout: &Layout, focused: &PaneId, area: Rect, target: &str) -> Option<PaneId> {
    let rects = layout_rects(layout, area);
    let (_, current) = rects.iter().find(|(pane, _)| pane == focused)?.clone();
    let cx = i32::from(current.x);
    let cy = i32::from(current.y);
    let cx_end = cx + i32::from(current.cols);
    let cy_end = cy + i32::from(current.rows);
    let center_x = cx + i32::from(current.cols) / 2;
    let center_y = cy + i32::from(current.rows) / 2;
    let mut best: Option<(PaneId, (i32, i32, i32))> = None;
    for (pane, rect) in rects {
        if pane == *focused {
            continue;
        }
        let x = i32::from(rect.x);
        let y = i32::from(rect.y);
        let x_end = x + i32::from(rect.cols);
        let y_end = y + i32::from(rect.rows);
        let (distance, overlap, alignment) = match target {
            "left" if x_end <= cx => (
                cx - x_end,
                (cy_end.min(y_end) - cy.max(y)).max(0),
                ((y + i32::from(rect.rows) / 2) - center_y).abs(),
            ),
            "right" if x >= cx_end => (
                x - cx_end,
                (cy_end.min(y_end) - cy.max(y)).max(0),
                ((y + i32::from(rect.rows) / 2) - center_y).abs(),
            ),
            "up" if y_end <= cy => (
                cy - y_end,
                (cx_end.min(x_end) - cx.max(x)).max(0),
                ((x + i32::from(rect.cols) / 2) - center_x).abs(),
            ),
            "down" if y >= cy_end => (
                y - cy_end,
                (cx_end.min(x_end) - cx.max(x)).max(0),
                ((x + i32::from(rect.cols) / 2) - center_x).abs(),
            ),
            _ => continue,
        };
        if overlap == 0 {
            continue;
        }
        let score = (distance, -overlap, alignment);
        if best
            .as_ref()
            .is_none_or(|(_, best_score)| score < *best_score)
        {
            best = Some((pane, score));
        }
    }
    best.map(|(pane, _)| pane)
}

fn focus(state: &Arc<ServerState>, session_target: Option<String>, target: &str) -> Result<()> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let session = inner
        .sessions
        .get_mut(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    if let Some(direction) = target.strip_prefix("direction:") {
        let window = &mut session.windows[session.active_window];
        let area = Rect {
            x: 0,
            y: 0,
            cols: session.cols,
            rows: session.rows,
        };
        if !matches!(direction, "left" | "right" | "up" | "down") {
            bail!("direction must be left, right, up, or down");
        }
        if let Some(pane) = directional_pane(&window.layout, &window.focused, area, direction)
            && window.focused != pane
        {
            window.focus_pane(&pane);
            session.revision += 1;
        }
        return Ok(());
    }
    if target == "last-pane" {
        let window = &mut session.windows[session.active_window];
        let Some(previous) = window.previous_focused.clone() else {
            return Ok(());
        };
        if !window.layout.contains(&previous) {
            window.previous_focused = None;
            return Ok(());
        }
        if window.focused != previous {
            window.focus_pane(&previous);
            session.revision += 1;
        }
        return Ok(());
    }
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
            window.focus_pane(&panes[next]);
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
            session.windows[window_index].focus_pane(pane);
            session.revision += 1;
            return Ok(());
        }
    }
    drop(inner);
    let pane = resolve_pane(state, Some(target), session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let session = inner.sessions.get_mut(&pane.session_id()).unwrap();
    for (window_index, window) in session.windows.iter().enumerate() {
        if window.layout.contains(&pane.id) {
            session.active_window = window_index;
            session.windows[window_index].focus_pane(&pane.id);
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
    let window_id = {
        let mut inner = state.inner.write().unwrap();
        let session = inner
            .sessions
            .get_mut(&pane.session_id())
            .ok_or_else(|| eyre!("session not found"))?;
        let mut zoomed_window = None;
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
                zoomed_window = Some(window.id.clone());
                break;
            }
        }
        zoomed_window
    };
    let Some(window_id) = window_id else {
        bail!("pane is not placed in a window");
    };
    resize_window_panes(state, &pane.session_id(), &window_id);
    Ok(())
}

fn apply_layout(
    state: &Arc<ServerState>,
    session_target: Option<String>,
    window_target: Option<String>,
    preset: crate::model::LayoutPreset,
) -> Result<()> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let (window_id, revision) = {
        let mut inner = state.inner.write().unwrap();
        let session = inner
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let window_index = resolve_window_in(session, window_target.as_deref())?;
        let window = &mut session.windows[window_index];
        let panes = window.layout.pane_ids();
        if panes.len() < 2 {
            bail!("layout presets need at least two panes");
        }
        window.layout = even_layout(&panes, preset).unwrap();
        window.zoomed = None;
        session.revision += 1;
        (window.id.clone(), session.revision)
    };
    resize_window_panes(state, &session_id, &window_id);
    state.event_for(
        "layout_applied",
        Some(&session_id),
        Some(&window_id),
        None,
        serde_json::json!({ "preset": preset, "revision": revision }),
    );
    Ok(())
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
            .filter_map(|(pane, mut rect)| {
                if let Some(zoomed) = &window.zoomed {
                    if zoomed == &pane {
                        rect = area;
                    } else {
                        return None;
                    }
                }
                Some((pane, rect.rows.max(1), rect.cols.max(1)))
            })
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
            for (pane, mut rect) in layout_rects(&window.layout, area) {
                if let Some(zoomed) = &window.zoomed {
                    if zoomed == &pane {
                        rect = area;
                    } else {
                        continue;
                    }
                }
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

struct RenameMatch {
    kind: &'static str,
    session: SessionId,
    window: Option<WindowId>,
    pane: Option<PaneId>,
    target: String,
}

fn rename_target(
    state: &Arc<ServerState>,
    target: &str,
    session_target: Option<&str>,
    kind_filter: Option<&str>,
    label: Option<String>,
) -> Result<RenameResult> {
    if let Some(kind) = kind_filter
        && !matches!(kind, "session" | "window" | "pane")
    {
        bail!("rename kind must be session, window, or pane");
    }
    let session_filter = session_target
        .map(|target| resolve_session(state, Some(target)))
        .transpose()?;
    let selected = {
        let inner = state.inner.read().unwrap();
        let mut matches = Vec::new();
        if kind_filter.is_none_or(|kind| kind == "pane") {
            for pane in inner.panes.values() {
                if session_filter
                    .as_ref()
                    .is_some_and(|session| pane.session_id() != *session)
                {
                    continue;
                }
                if pane.id.as_str() == target
                    || pane.label.read().unwrap().as_deref() == Some(target)
                    || matches_id(pane.id.as_str(), target)
                {
                    let window = inner
                        .sessions
                        .get(&pane.session_id())
                        .and_then(|session| {
                            session
                                .windows
                                .iter()
                                .find(|window| window.layout.contains(&pane.id))
                        })
                        .map(|window| window.id.clone());
                    matches.push(RenameMatch {
                        kind: "pane",
                        session: pane.session_id(),
                        window,
                        pane: Some(pane.id.clone()),
                        target: pane.id.as_str().to_owned(),
                    });
                }
            }
        }
        if kind_filter.is_none_or(|kind| kind == "window") {
            for session in inner.sessions.values() {
                if session_filter
                    .as_ref()
                    .is_some_and(|selected| session.id != *selected)
                {
                    continue;
                }
                for window in &session.windows {
                    if window.id.as_str() == target
                        || window.label.as_deref() == Some(target)
                        || matches_id(window.id.as_str(), target)
                    {
                        matches.push(RenameMatch {
                            kind: "window",
                            session: session.id.clone(),
                            window: Some(window.id.clone()),
                            pane: None,
                            target: window.id.as_str().to_owned(),
                        });
                    }
                }
            }
        }
        if kind_filter.is_none_or(|kind| kind == "session") {
            for session in inner.sessions.values() {
                if session_filter
                    .as_ref()
                    .is_some_and(|selected| session.id != *selected)
                {
                    continue;
                }
                if session.id.as_str() == target
                    || session.label.as_deref() == Some(target)
                    || matches_id(session.id.as_str(), target)
                {
                    matches.push(RenameMatch {
                        kind: "session",
                        session: session.id.clone(),
                        window: None,
                        pane: None,
                        target: session.id.as_str().to_owned(),
                    });
                }
            }
        }
        match matches.len() {
            0 => bail!("rename target not found: {target}"),
            1 => matches.pop().unwrap(),
            _ => bail!("rename target is ambiguous: {target}; pass --kind"),
        }
    };

    {
        let mut inner = state.inner.write().unwrap();
        match selected.kind {
            "pane" => {
                let pane = selected
                    .pane
                    .as_ref()
                    .and_then(|pane| inner.panes.get(pane).cloned())
                    .ok_or_else(|| eyre!("pane closed before it could be renamed"))?;
                let old_label = pane.label.read().unwrap().clone();
                *pane.label.write().unwrap() = label.clone();
                inner.reindex_pane_label(&pane, old_label, label.clone());
            }
            "window" => {
                let session = inner
                    .sessions
                    .get_mut(&selected.session)
                    .ok_or_else(|| eyre!("session closed before it could be renamed"))?;
                let window = session
                    .windows
                    .iter_mut()
                    .find(|window| selected.window.as_ref() == Some(&window.id))
                    .ok_or_else(|| eyre!("window closed before it could be renamed"))?;
                window.label = label.clone();
                session.revision += 1;
            }
            _ => {
                let session = inner
                    .sessions
                    .get_mut(&selected.session)
                    .ok_or_else(|| eyre!("session closed before it could be renamed"))?;
                let session_id = session.id.clone();
                let old_label = session.label.clone();
                session.label = label.clone();
                session.revision += 1;
                inner.reindex_session_label(&session_id, old_label, label.clone());
            }
        }
    }

    state.event_for(
        match selected.kind {
            "pane" => "pane_renamed",
            "window" => "window_renamed",
            _ => "session_renamed",
        },
        Some(&selected.session),
        selected.window.as_ref(),
        selected.pane.as_ref(),
        serde_json::json!({"label": label}),
    );
    Ok(RenameResult {
        target: selected.target,
        kind: selected.kind.into(),
        label,
    })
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
                    let completes = match wait_kind.as_str() {
                        "pane" => matches!(event.kind.as_str(), "pane_exited" | "pane_closed"),
                        "window" => event.kind == "window_closed",
                        _ => event.kind == "session_destroyed",
                    };
                    if matches && completes {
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
    if let Some(pane) = inner.panes.get(target)
        && session_filter
            .as_ref()
            .is_none_or(|session| pane.session_id() == *session)
    {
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
    for pane in inner.panes.values() {
        if pane.id.as_str() == target
            || matches_id(pane.id.as_str(), target)
            || pane.label.read().unwrap().as_deref() == Some(target)
        {
            if let Some(session) = session_filter.as_ref()
                && pane.session_id() != *session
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
    for (id, tombstone) in &inner.tombstones {
        if matches_id(id, target) {
            return Some((tombstone.kind.clone(), tombstone.status, true, id.clone()));
        }
    }
    if let Some(session) = inner.sessions.get(target) {
        return Some((
            "session".into(),
            None,
            false,
            session.id.as_str().to_owned(),
        ));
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

fn event_kind_matches(patterns: &[String], kind: &str) -> bool {
    patterns.is_empty()
        || patterns.iter().any(|pattern| {
            if let Some(prefix) = pattern.strip_suffix('*') {
                kind.starts_with(prefix)
            } else {
                pattern == kind
            }
        })
}
fn window_for_pane(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    pane_id: &PaneId,
) -> Option<WindowId> {
    let inner = state.inner.read().unwrap();
    inner
        .sessions
        .get(session_id)?
        .windows
        .iter()
        .find(|window| window.layout.contains(pane_id))
        .map(|window| window.id.clone())
}

fn cached_event_frame(state: &Arc<ServerState>, event: &Event) -> std::io::Result<Frame> {
    let mut cache = state.event_frames.lock().unwrap();
    if let Some(frame) = cache.get(&event.sequence) {
        return Ok(frame.clone());
    }
    let frame = wire::encode_event(event)?;
    if cache.len() >= 128 {
        cache.clear();
    }
    cache.insert(event.sequence, frame.clone());
    Ok(frame)
}

fn subscribe_events(
    state: Arc<ServerState>,
    session: Option<String>,
    all: bool,
    kinds: Vec<String>,
    outgoing: mpsc::Sender<Frame>,
) -> Result<()> {
    let session_filter = session
        .map(|target| resolve_session(&state, Some(&target)))
        .transpose()?;
    let mut events = state.events.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    if !all && event.kind.starts_with("client_") {
                        continue;
                    }
                    if !event_kind_matches(&kinds, &event.kind) {
                        continue;
                    }
                    if session_filter
                        .as_ref()
                        .is_some_and(|session| event.session.as_ref() != Some(session))
                    {
                        continue;
                    }
                    let Ok(frame) = cached_event_frame(&state, &event) else {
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
    Ok(())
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
        match build_snapshot(&state, &session_id, last) {
            Some((version, Some(snapshot))) => {
                last = Some(version);
                let frame = Frame {
                    kind: wire::FRAME_SNAPSHOT,
                    payload: encode_snapshot(&snapshot),
                };
                if outgoing.try_send(frame).is_err() {
                    tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                }
            }
            Some((version, None)) => {
                last = Some(version);
            }
            None => break,
        }
    }
}

fn build_snapshot(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    unchanged_version: Option<u64>,
) -> Option<(u64, Option<Snapshot>)> {
    let (revision, dirty_version, session_label, window_label, focused, zoomed, area, pane_handles) = {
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
        let mut dirty_version = session.revision;
        let mut pane_handles = Vec::with_capacity(pane_rects.len());
        for (pane_id, rect) in pane_rects {
            let handle = inner.panes.get(&pane_id).cloned()?;
            let pane_dirty = handle.dirty.load(Ordering::Relaxed);
            dirty_version = dirty_version.wrapping_add(pane_dirty);
            pane_handles.push((pane_id, rect, handle, pane_dirty));
        }
        (
            session.revision,
            dirty_version,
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
    let handles = pane_handles;
    if unchanged_version == Some(dirty_version) {
        return Some((dirty_version, None));
    }
    let mut panes = Vec::with_capacity(handles.len());
    for (pane_id, mut rect, handle, pane_dirty) in handles {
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
            input_locked: handle.input_locked.load(Ordering::Relaxed),
            rows,
        });
    }
    Some((
        dirty_version,
        Some(Snapshot {
            revision,
            cols: area.cols,
            rows: area.rows,
            session_label,
            window_label,
            panes,
        }),
    ))
}

pub async fn connect_stream(endpoint: &str) -> Result<TcpStream> {
    let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
    if let Ok(mut socket) = address.parse::<SocketAddr>() {
        if socket.ip().is_unspecified() {
            socket.set_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        }
        return Ok(TcpStream::connect(socket).await?);
    }
    Ok(TcpStream::connect(address).await?)
}

#[cfg(test)]
mod tests {
    use super::Inner;
    use super::matches_id;
    use super::*;
    use super::{Layout, TITLE_SLOTS, Window};
    use crate::model::{PaneId, WindowId};
    use std::collections::HashMap;

    #[tokio::test]
    async fn event_broadcasts_share_one_event_allocation() {
        let temp = tempfile::tempdir().unwrap();
        let state = Arc::new(ServerState::new(
            temp.path().to_path_buf(),
            "test".into(),
            "token".into(),
            100,
            chrono::Utc::now(),
            Duration::from_millis(30_000),
        ));
        let mut first = state.events.subscribe();
        let mut second = state.events.subscribe();
        state.event_for("test_event", None, None, None, serde_json::Value::Null);
        let first = first.recv().await.unwrap();
        let second = second.recv().await.unwrap();
        assert!(Arc::ptr_eq(&first, &second));
    }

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

    #[test]
    fn osc52_paste_replies_with_the_shared_clipboard() {
        let clipboard = Arc::new(RwLock::new(Some(
            clipboard_data("c".into(), "cGFzdGUgbWU=").unwrap(),
        )));
        let mut parser = vt100::Parser::new_with_callbacks(
            24,
            80,
            0,
            PaneCallbacks::new(Arc::clone(&clipboard)),
        );
        parser.process(b"\x1b]52;c;?\x07");
        let callbacks = parser.callbacks_mut();
        let chunks = std::mem::take(&mut callbacks.reply_chunks);
        assert!(callbacks.replies.is_empty());
        assert_eq!(chunks.len(), 1);
        assert_eq!(&chunks[0][..], b"\x1b]52;c;cGFzdGUgbWU=\x07");

        parser.process(b"\x1b]52;c;?\x07");
        let callbacks = parser.callbacks_mut();
        let repeated = std::mem::take(&mut callbacks.reply_chunks);
        assert_eq!(repeated.len(), 1);
        assert_eq!(repeated[0].as_ptr(), chunks[0].as_ptr());
    }

    #[test]
    fn oversized_osc52_copies_are_ignored() {
        let clipboard = Arc::new(RwLock::new(None));
        let mut parser = vt100::Parser::new_with_callbacks(
            24,
            80,
            0,
            PaneCallbacks::new(Arc::clone(&clipboard)),
        );
        let payload =
            base64::engine::general_purpose::STANDARD.encode(vec![b'x'; MAX_CLIPBOARD_BYTES + 1]);
        let mut sequence = b"\x1b]52;c;".to_vec();
        sequence.extend_from_slice(payload.as_bytes());
        sequence.push(b'\x07');
        parser.process(&sequence);
        assert!(clipboard.read().unwrap().is_none());
    }

    #[test]
    fn changing_focus_clears_zoom() {
        let first = PaneId::new();
        let second = PaneId::new();
        let mut window = Window {
            id: WindowId::new(),
            label: None,
            layout: Layout::Pane(first.clone()),
            focused: first,
            previous_focused: None,
            zoomed: Some(second.clone()),
        };
        window.focus_pane(&second);
        assert_eq!(window.zoomed, Some(second));
        let first = window.previous_focused.clone().unwrap();
        window.focus_pane(&first);
        assert_eq!(window.zoomed, None);
    }

    #[test]
    fn id_prefix_matching_ignores_uuid_hyphens() {
        let id = "pane:123e4567-e89b-42d3-a456-426614174000";
        assert!(matches_id(id, id));
        assert!(matches_id(id, "4174000"));
        assert!(matches_id(id, "123e4567e89b"));
        assert!(!matches_id(id, "123e-4567"));
        assert!(!matches_id(id, "999"));
    }

    #[test]
    fn osc_program_status_reports_records_and_answers_detection() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(
            b"\x1b]7501;state=blocked:kind=permission:progress=42:app=terraform:msg=QXBwbHk/\x1b\\",
        );
        let callbacks = parser.callbacks_mut();
        let record = callbacks.program_records.get("").unwrap();
        assert_eq!(record.state, crate::model::ProgramState::Blocked);
        assert_eq!(
            record.kind,
            Some(crate::model::ProgramBlockedKind::Permission)
        );
        assert_eq!(record.progress, Some(42));
        assert_eq!(record.app.as_deref(), Some("terraform"));
        assert_eq!(record.message.as_deref(), Some("Apply?"));
        assert!(callbacks.program_status_changed);

        callbacks.program_status_changed = false;
        parser.process(b"\x1b]7501;?\x1b\\");
        assert_eq!(
            parser.callbacks_mut().replies,
            b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
        );
    }

    #[test]
    fn osc_program_status_applies_lifetimes_limits_and_clearing() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b]7501;state=working:id=build\x07");
        parser.process(b"\x1b]7501;state=blocked:id=build/test\x07");
        assert_eq!(parser.callbacks().program_records.len(), 2);
        parser.process(b"\x1b]133;A\x07");
        assert!(parser.callbacks().program_records.is_empty());

        parser.process(b"\x1b]7501;state=done:id=build\x07");
        parser.process(b"\x1b]7501;state=error:id=build/test\x07");
        parser.process(b"\x1b]133;A\x07");
        assert_eq!(parser.callbacks().program_records.len(), 2);
        parser.process(b"\x1b]7501;state=clear:id=build\x07");
        assert!(parser.callbacks().program_records.is_empty());

        parser.process(b"\x1b]7501;state=idle:msg=Cg==\x07");
        assert!(parser.callbacks().program_records.is_empty());

        parser.process(b"\x1b]7501;state=done:id=build\x07");
        parser.process(b"\x1bc");
        assert!(parser.callbacks().program_records.is_empty());

        parser.process(b"\x1b]7501;state=idle:app=cargo:id=build\x07");
        parser.process(b"\x1b]7501;state=working:id=build/test\x07");
        let records = program_records_with_inherited_apps(&parser.callbacks().program_records);
        assert_eq!(
            records
                .iter()
                .find(|record| record.id == "build/test")
                .and_then(|record| record.app.as_deref()),
            Some("cargo")
        );
        assert!(decode_program_status_text(b"QUFB", 2).is_none());
    }

    #[test]
    fn osc_program_status_enforces_report_and_record_limits() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b]7501;state=idle:thiskeyisfartoolong=1\x07");
        assert!(parser.callbacks().program_records.is_empty());

        let oversized = format!("\x1b]7501;state=idle:app={}\x07", "a".repeat(4087));
        parser.process(oversized.as_bytes());
        assert!(parser.callbacks().program_records.is_empty());

        for index in 0..257 {
            parser.process(format!("\x1b]7501;state=idle:id=record-{index}\x07").as_bytes());
        }
        assert_eq!(parser.callbacks().program_records.len(), 256);
        assert!(!parser.callbacks().program_records.contains_key("record-0"));
        assert!(
            parser
                .callbacks()
                .program_records
                .contains_key("record-256")
        );

        parser.process(b"\x1b]7501;state=idle:id=record-1\x07");
        parser.process(b"\x1b]7501;state=idle:id=record-257\x07");
        assert!(parser.callbacks().program_records.contains_key("record-1"));
        assert!(!parser.callbacks().program_records.contains_key("record-2"));
        assert!(
            parser
                .callbacks()
                .program_records
                .contains_key("record-257")
        );
    }

    #[test]
    fn pane_activity_uses_structured_status_before_idle_fallback() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b]7501;state=blocked:kind=permission\x07");
        let core = PaneCore {
            parser,
            status: PaneStatus::Running,
            rows: 24,
            cols: 80,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
            last_output_at: Instant::now() - Duration::from_secs(60),
            output_generation: 0,
            idle_reported: false,
            last_activity: crate::model::PaneActivity::Running,
            pending_activity_events: Vec::new(),
        };
        assert_eq!(
            pane_activity(&core, Duration::from_secs(30)),
            crate::model::PaneActivity::WaitingForApproval
        );

        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"plain");
        let core = PaneCore {
            parser,
            status: PaneStatus::Running,
            rows: 24,
            cols: 80,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
            last_output_at: Instant::now() - Duration::from_secs(60),
            output_generation: 0,
            idle_reported: false,
            last_activity: crate::model::PaneActivity::Running,
            pending_activity_events: Vec::new(),
        };
        assert_eq!(
            pane_activity(&core, Duration::from_secs(30)),
            crate::model::PaneActivity::Idle
        );
    }

    #[test]
    fn status_change_events_keep_reports_cleared_in_the_same_output_batch() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b]7501;state=done\x07\x1b]7501;state=clear\x07");
        let mut core = PaneCore {
            parser,
            status: PaneStatus::Running,
            rows: 24,
            cols: 80,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
            last_output_at: Instant::now(),
            output_generation: 0,
            idle_reported: false,
            last_activity: crate::model::PaneActivity::Running,
            pending_activity_events: Vec::new(),
        };
        let change = take_program_status_change(&mut core).unwrap();
        assert!(change.records.is_empty());
        assert_eq!(change.reports.len(), 1);
        assert_eq!(change.reports[0].state, crate::model::ProgramState::Done);
        assert_eq!(change.activity_records.len(), 2);
        assert_eq!(
            change.activity_records[0]
                .as_ref()
                .map(|record| record.state),
            Some(crate::model::ProgramState::Done)
        );
        assert!(change.activity_records[1].is_none());

        for record in &change.activity_records {
            let activity =
                pane_activity_with_record(&core, Duration::from_secs(30), record.as_ref());
            queue_activity_transition(&mut core, activity);
        }
        assert_eq!(
            core.pending_activity_events,
            vec![
                (
                    crate::model::PaneActivity::Running,
                    crate::model::PaneActivity::Done
                ),
                (
                    crate::model::PaneActivity::Done,
                    crate::model::PaneActivity::Running
                ),
            ]
        );
    }

    #[test]
    fn full_reset_records_the_cleared_activity_before_the_next_report() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b]7501;state=working\x07\x1bc\x1b]7501;state=working\x07");
        let mut core = PaneCore {
            parser,
            status: PaneStatus::Running,
            rows: 24,
            cols: 80,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
            last_output_at: Instant::now(),
            output_generation: 0,
            idle_reported: false,
            last_activity: crate::model::PaneActivity::Running,
            pending_activity_events: Vec::new(),
        };
        let change = take_program_status_change(&mut core).unwrap();
        assert_eq!(change.activity_records.len(), 3);
        assert_eq!(
            change
                .activity_records
                .iter()
                .map(|record| record.as_ref().map(|record| record.state))
                .collect::<Vec<_>>(),
            vec![
                Some(crate::model::ProgramState::Working),
                None,
                Some(crate::model::ProgramState::Working),
            ]
        );
    }

    #[test]
    fn explicit_idle_status_does_not_count_as_heuristic_idle() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b]7501;state=idle\x07");
        let core = PaneCore {
            parser,
            status: PaneStatus::Running,
            rows: 24,
            cols: 80,
            output_bytes: 0,
            title: None,
            formatted_rows: None,
            last_output_at: Instant::now() - Duration::from_secs(60),
            output_generation: 0,
            idle_reported: false,
            last_activity: crate::model::PaneActivity::Running,
            pending_activity_events: Vec::new(),
        };
        assert_eq!(
            pane_activity(&core, Duration::from_secs(30)),
            crate::model::PaneActivity::Idle
        );
        assert!(!pane_heuristic_idle(&core, Duration::from_secs(30)));
    }

    #[test]
    fn automation_event_json_truncates_oversized_status_snapshots() {
        let mut event = Event::new("program_status_changed");
        event.data = serde_json::json!({
            "records": [{
                "id": "",
                "state": "blocked",
                "msg": "x".repeat(64 * 1024),
            }]
        });
        let json = ServerState::automation_event_json(&event);
        assert!(json.len() <= ServerState::MAX_AUTOMATION_EVENT_ENV_BYTES);
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["data"]["truncated"], true);
        assert_eq!(value["data"]["records_omitted"], 1);
    }

    #[test]
    fn terminal_information_queries_have_replies() {
        for (query, reply) in [
            (b"\x1b[c".as_slice(), b"\x1b[?1;2c".as_slice()),
            (b"\x1b[0c".as_slice(), b"\x1b[?1;2c".as_slice()),
            (b"\x1b[>c".as_slice(), b"\x1b[>0;0;0c".as_slice()),
            (b"\x1b[>0c".as_slice(), b"\x1b[>0;0;0c".as_slice()),
            (b"\x1b[18t".as_slice(), b"\x1b[8;24;80t".as_slice()),
        ] {
            let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
            parser.process(query);
            assert_eq!(parser.callbacks_mut().replies, reply);
        }
    }

    #[test]
    fn resize_requests_apply_before_later_size_queries() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b[8;10;20t\x1b[18t");
        assert_eq!(parser.callbacks_mut().replies, b"\x1b[8;10;20t");
    }

    #[test]
    fn zero_sized_resize_requests_are_ignored() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 0, PaneCallbacks::default());
        parser.process(b"\x1b[8;0;20tabc\x1b[8;10;20t\x1b[18t");
        assert_eq!(parser.callbacks_mut().replies, b"\x1b[8;10;20t");
        assert_eq!(parser.screen().size(), (10, 20));
    }

    #[test]
    fn repeated_same_size_resize_preserves_pending_wraps() {
        let mut parser = vt100::Parser::new_with_callbacks(2, 3, 0, PaneCallbacks::default());
        parser.process(b"abc\x1b[8;2;3t");
        parser.screen_mut().set_size(2, 3);
        parser.process(b"d");
        assert_eq!(parser.screen().cell(0, 2).unwrap().contents(), "c");
        assert_eq!(parser.screen().cell(1, 0).unwrap().contents(), "d");
    }

    #[test]
    fn tombstone_reclamation_evicts_oldest_entries() {
        let mut inner = Inner {
            sessions: HashMap::new(),
            session_target_index: SessionTargetIndex::default(),
            panes: HashMap::new(),
            pane_target_index: PaneTargetIndex::default(),
            tombstones: HashMap::new(),
            next_tombstone: 0,
        };
        for index in 0..1_280 {
            inner.insert_tombstone(format!("pane:{index}"), "pane".into(), Some(0));
        }
        assert_eq!(inner.tombstones.len(), 1024);
        assert!(!inner.tombstones.contains_key("pane:255"));
        assert!(inner.tombstones.contains_key("pane:256"));
        assert!(inner.tombstones.contains_key("pane:1279"));
    }
}

use crate::journal::{EventJournal, EventJournalEntry, EventJournalOptions, journal_file};
use crate::model::{
    CaptureFormat, CommandSpec, DEFAULT_COLS, DEFAULT_ROWS, Event, Layout, NodeId, NodeInfo,
    PaneActivityInfo, PaneId, PaneInfo, PaneStatus, Rect, SessionId, SessionInfo,
    SessionInspection, SplitAxis, SplitDirection, WindowId, WindowInfo, WindowLayoutPreset,
    even_layout, layout_rects,
};
use crate::render::{
    Snapshot, SnapshotPane, capture_html_limited, capture_text_limited, capture_vt_limited,
    compress_encoded_snapshot, compress_encoded_snapshot_zstd_with, encode_snapshot,
    encode_snapshot_delta, pane_rows, snapshot_zstd_compressor,
};
use crate::wire::{
    self, AttachAccept, ClipboardContents, CreatedPane, CreatedSession, EventJournalStatus, Frame,
    MAX_CLIPBOARD_BYTES, PaneCwdResult, PaneListResult, RenameResult, Request, RequestEnvelope,
    Response, ResponseEnvelope, ServerStatus, SessionInspectionResult, SessionListResult,
    WaitResult, WindowListResult,
};
use base64::Engine as _;
use bytes::Bytes;
use eyre::{Context as _, Result, bail, eyre};
use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc, oneshot};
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

const SESSION_STORE_MAGIC: u32 = 0x484c4d53;
const SESSION_STORE_VERSION: u32 = 1;

fn session_store_dir(root: &Path) -> PathBuf {
    root.join("sessions")
}

fn session_store_file_name(id: &SessionId) -> String {
    let mut name = String::with_capacity(id.as_str().len() + 4);
    for ch in id.as_str().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
            name.push(ch);
        } else {
            name.push('_');
        }
    }
    name.push_str(".bin");
    name
}

fn session_store_path(root: &Path, id: &SessionId) -> PathBuf {
    session_store_dir(root).join(session_store_file_name(id))
}

#[derive(Serialize)]
struct StoredSessionRef<'a> {
    magic: u32,
    version: u32,
    id: &'a SessionId,
    label: &'a Option<String>,
    active_window: &'a WindowId,
    revision: u64,
    rows: u16,
    cols: u16,
    windows: Vec<StoredWindowRef<'a>>,
    panes: Vec<StoredPaneRef<'a>>,
}

#[derive(Serialize)]
struct StoredWindowRef<'a> {
    id: &'a WindowId,
    label: &'a Option<String>,
    layout: &'a Layout,
    focused: &'a PaneId,
    previous_focused: &'a Option<PaneId>,
    zoomed: &'a Option<PaneId>,
}

#[derive(Serialize)]
struct StoredPaneRef<'a> {
    id: &'a PaneId,
    label: Option<String>,
    cwd: &'a Option<String>,
    command: &'a CommandSpec,
    keep_open: bool,
    resume: bool,
    scrollback: Option<usize>,
    input_locked: bool,
    running: bool,
}

#[derive(Debug, Deserialize)]
struct StoredSession {
    magic: u32,
    version: u32,
    id: SessionId,
    label: Option<String>,
    active_window: WindowId,
    revision: u64,
    rows: u16,
    cols: u16,
    windows: Vec<StoredWindow>,
    panes: Vec<StoredPane>,
}

#[derive(Clone, Debug, Deserialize)]
struct StoredWindow {
    id: WindowId,
    label: Option<String>,
    layout: Layout,
    focused: PaneId,
    previous_focused: Option<PaneId>,
    zoomed: Option<PaneId>,
}

#[derive(Clone, Debug, Deserialize)]
struct StoredPane {
    id: PaneId,
    label: Option<String>,
    cwd: Option<String>,
    command: CommandSpec,
    keep_open: bool,
    resume: bool,
    scrollback: Option<usize>,
    input_locked: bool,
    running: bool,
}

impl StoredPane {
    fn spawn_request(&self) -> crate::wire::SpawnRequest {
        crate::wire::SpawnRequest {
            argv: self.command.argv.clone(),
            cwd: self.cwd.clone(),
            keep_open: self.keep_open,
            resume: self.resume,
            shell: self.command.shell.clone(),
            shell_none: self.command.shell_none,
            interactive: self.command.interactive,
            env: self.command.env.clone(),
            label: self.label.clone(),
            scrollback: self.scrollback,
            rows: None,
            cols: None,
            stream_output: false,
        }
    }
}

struct StoredSessionFile {
    record: StoredSession,
    fixed_viewport: bool,
    modified: std::time::SystemTime,
}

fn decode_session_store(bytes: &[u8]) -> Option<(StoredSession, bool)> {
    let mut remaining = bytes;
    let record = bincode::deserialize_from(&mut remaining).ok()?;
    match remaining {
        [] => Some((record, false)),
        [1] => Some((record, true)),
        _ => None,
    }
}

fn load_session_records(root: &Path) -> Vec<StoredSessionFile> {
    let Ok(entries) = std::fs::read_dir(session_store_dir(root)) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "bin"))
        .collect();
    paths.sort();
    let mut sessions = Vec::new();
    for path in paths {
        let loaded = std::fs::read(&path)
            .ok()
            .and_then(|bytes| decode_session_store(&bytes));
        match loaded {
            Some((session, fixed_viewport))
                if session.magic == SESSION_STORE_MAGIC
                    && session.version == SESSION_STORE_VERSION =>
            {
                let modified = path
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                sessions.push(StoredSessionFile {
                    record: session,
                    fixed_viewport,
                    modified,
                });
            }
            Some(_) => tracingless_eprintln(format_args!(
                "ignoring unsupported mux session store file {}\n",
                path.display()
            )),
            None => tracingless_eprintln(format_args!(
                "ignoring invalid mux session store file {}\n",
                path.display()
            )),
        }
    }
    sessions
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum ResizePolicy {
    #[default]
    ActiveClient,
    Smallest,
    Fixed,
}

impl ResizePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ActiveClient => "active-client",
            Self::Smallest => "smallest",
            Self::Fixed => "fixed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenOptions {
    pub host: std::net::IpAddr,
    pub port: u16,
    pub tailscale_auth: bool,
    pub resize_policy: ResizePolicy,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            host: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port: 0,
            tailscale_auth: false,
            resize_policy: ResizePolicy::ActiveClient,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NodeOptions {
    pub name: Option<String>,
    pub tags: Vec<String>,
}

impl NodeOptions {
    pub fn with_env_fallback(mut self) -> Self {
        if self.name.is_none() {
            self.name = std::env::var("HYPERLATTICE_NODE_NAME").ok();
        }
        if self.tags.is_empty()
            && let Some(tags) = std::env::var("HYPERLATTICE_NODE_TAGS").ok()
        {
            self.tags = tags
                .split(',')
                .map(str::trim)
                .filter(|tag| !tag.is_empty())
                .map(str::to_owned)
                .collect();
        }
        self
    }
}

pub fn node_file(root: &Path) -> PathBuf {
    root.join("node.json")
}

fn valid_node_name(name: &str) -> bool {
    !name.is_empty() && name.chars().count() <= 64 && name.chars().all(|ch| !ch.is_control())
}

fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for tag in tags {
        let tag = tag.trim().to_ascii_lowercase();
        if !tag.is_empty()
            && tag.len() <= 64
            && tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            && !normalized.contains(&tag)
        {
            normalized.push(tag);
        }
    }
    normalized.sort();
    normalized
}

fn command_output_text(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

pub fn default_node_name() -> String {
    if let Some(name) = std::env::var_os("HYPERLATTICE_NODE_NAME")
        .map(|value| value.to_string_lossy().trim().to_owned())
        .filter(|name| valid_node_name(name))
    {
        return name;
    }
    if let Some(name) = std::env::var_os("HOSTNAME")
        .map(|value| value.to_string_lossy().trim().to_owned())
        .filter(|name| valid_node_name(name))
    {
        return name;
    }
    if cfg!(target_os = "macos")
        && let Some(name) = command_output_text("scutil", &["--get", "LocalHostName"])
            .filter(|name| valid_node_name(name))
    {
        return name;
    }
    if let Some(name) = command_output_text("hostname", &[]).filter(|name| valid_node_name(name)) {
        return name;
    }
    if let Some(name) = std::env::var_os("COMPUTERNAME")
        .map(|value| value.to_string_lossy().trim().to_owned())
        .filter(|name| valid_node_name(name))
    {
        return name;
    }
    "node".into()
}

fn write_json_owner_only(path: &Path, value: &impl Serialize) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub fn load_or_create_node(root: &Path, options: NodeOptions) -> Result<NodeInfo> {
    let options = options.with_env_fallback();
    let path = node_file(root);
    let stored = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<NodeInfo>(&bytes).ok());
    let mut node = stored.unwrap_or_else(|| NodeInfo {
        id: NodeId::new(),
        name: default_node_name(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        tags: Vec::new(),
    });
    let original = node.clone();
    if let Some(name) = options
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| valid_node_name(name))
    {
        node.name = name.to_owned();
    }
    if !options.tags.is_empty() {
        node.tags = normalize_tags(&options.tags);
    }
    node.os = std::env::consts::OS.into();
    node.arch = std::env::consts::ARCH.into();
    let mut capability_tags = vec![node.os.clone(), node.arch.clone()];
    capability_tags.extend(node.tags.iter().cloned());
    node.tags = normalize_tags(&capability_tags);
    if node != original || !path.exists() {
        write_json_owner_only(&path, &node)?;
    }
    Ok(node)
}

pub async fn run_server(root: PathBuf, scrollback: usize) -> Result<()> {
    run_server_with_listen(root, scrollback, ListenOptions::default()).await
}

fn detach_from_spawning_session() {
    #[cfg(unix)]
    if std::env::var_os("HYPERLATTICE_MUX_DETACHED").is_some() {
        // Detached daemons must survive the terminal session that spawned
        // them: without their own session they share the spawning process
        // group and die when that terminal closes.
        let _ = nix::unistd::setsid();
    }
}

pub async fn run_server_with_listen(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
) -> Result<()> {
    run_server_with_node(root, scrollback, listen, NodeOptions::default()).await
}

pub async fn run_server_with_node(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    node_options: NodeOptions,
) -> Result<()> {
    detach_from_spawning_session();
    run_server_inner(
        root,
        scrollback,
        listen,
        node_options,
        configured_idle_timeout(),
        EventJournalOptions::default(),
    )
    .await
}

#[doc(hidden)]
pub async fn run_server_with_idle_timeout(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    idle_timeout: Duration,
) -> Result<()> {
    run_server_inner(
        root,
        scrollback,
        listen,
        NodeOptions::default(),
        idle_timeout,
        EventJournalOptions::default(),
    )
    .await
}

pub async fn run_server_with_event_journal(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    event_journal: EventJournalOptions,
) -> Result<()> {
    run_server_with_node_and_event_journal(
        root,
        scrollback,
        listen,
        NodeOptions::default(),
        event_journal,
    )
    .await
}

pub async fn run_server_with_node_and_event_journal(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    node_options: NodeOptions,
    event_journal: EventJournalOptions,
) -> Result<()> {
    event_journal.validate().map_err(|error| eyre!(error))?;
    detach_from_spawning_session();
    run_server_inner(
        root,
        scrollback,
        listen,
        node_options,
        configured_idle_timeout(),
        event_journal,
    )
    .await
}

#[doc(hidden)]
pub async fn run_server_with_idle_timeout_and_event_journal(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    idle_timeout: Duration,
    event_journal: EventJournalOptions,
) -> Result<()> {
    event_journal.validate().map_err(|error| eyre!(error))?;
    run_server_inner(
        root,
        scrollback,
        listen,
        NodeOptions::default(),
        idle_timeout,
        event_journal,
    )
    .await
}

async fn run_server_inner(
    root: PathBuf,
    scrollback: usize,
    listen: ListenOptions,
    node_options: NodeOptions,
    idle_timeout: Duration,
    event_journal: EventJournalOptions,
) -> Result<()> {
    std::fs::create_dir_all(&root)
        .with_context(|| format!("could not create {}", root.display()))?;
    let node = load_or_create_node(&root, node_options)?;
    let listener = TcpListener::bind((listen.host, listen.port)).await?;
    let endpoint = format!("tcp://{}", listener.local_addr()?);
    #[cfg(unix)]
    let unix_socket = root.join("control.sock");
    #[cfg(unix)]
    let unix_listener = {
        if unix_socket.exists() {
            let _ = std::fs::remove_file(&unix_socket);
        }
        match UnixListener::bind(&unix_socket) {
            Ok(listener) => {
                use std::os::unix::fs::PermissionsExt as _;
                let _ =
                    std::fs::set_permissions(&unix_socket, std::fs::Permissions::from_mode(0o600));
                Some(listener)
            }
            Err(error) => {
                tracingless_eprintln(format_args!(
                    "mux Unix socket unavailable at {}: {error}\n",
                    unix_socket.display()
                ));
                None
            }
        }
    };
    let file = ServerFile {
        pid: std::process::id(),
        endpoint: endpoint.clone(),
        token: Uuid::new_v4().to_string(),
        version: env!("CARGO_PKG_VERSION").into(),
        started: chrono::Utc::now(),
    };
    let state = Arc::new(ServerState::new_with_event_journal(
        root.clone(),
        ServerStateOptions {
            endpoint,
            token: file.token.clone(),
            scrollback,
            started: file.started,
            node,
            tailscale_auth: listen.tailscale_auth,
            resize_policy: listen.resize_policy,
            idle_timeout,
        },
        event_journal,
    ));
    restore_sessions(&state);
    crate::agents::restore(&state);
    let _ = state.memory_bytes();
    spawn_session_store_worker(Arc::clone(&state));
    write_server_file(&root, &file)?;
    spawn_idle_monitor(&state);
    spawn_output_flush_monitor(&state);
    crate::agents::spawn_reporter(&state);
    let shutdown = Arc::clone(&state.shutdown);
    let accept_state = Arc::clone(&state);
    let shutdown_root = root.clone();
    tokio::spawn(async move {
        shutdown.notified().await;
        accept_state.persist_automations();
        let _ = std::fs::remove_file(server_file(&shutdown_root));
        #[cfg(unix)]
        let _ = std::fs::remove_file(shutdown_root.join("control.sock"));
        drop(accept_state);
    });
    let tailscale_auth = listen.tailscale_auth;
    loop {
        #[cfg(unix)]
        if let Some(unix_listener) = unix_listener.as_ref() {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, peer_addr) = accepted?;
                    stream.set_nodelay(true)?;
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        if let Err(error) = handle_connection(stream, state, tailscale_auth, Some(peer_addr)).await {
                            tracingless_eprintln(format_args!("mux client error: {error}\n"));
                        }
                    });
                }
                accepted = unix_listener.accept() => {
                    let (stream, _) = accepted?;
                    let state = Arc::clone(&state);
                    tokio::spawn(async move {
                        if let Err(error) = handle_connection(stream, state, tailscale_auth, None).await {
                            tracingless_eprintln(format_args!("mux client error: {error}\n"));
                        }
                    });
                }
                () = state.shutdown.notified() => {
                    break;
                }
            }
            continue;
        }
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, peer_addr) = accepted?;
                stream.set_nodelay(true)?;
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    if let Err(error) = handle_connection(stream, state, tailscale_auth, Some(peer_addr)).await {
                        tracingless_eprintln(format_args!("mux client error: {error}\n"));
                    }
                });
            }
            () = state.shutdown.notified() => {
                break;
            }
        }
    }
    if let Err(error) = state.persist_sessions() {
        tracingless_eprintln(format_args!(
            "could not persist mux sessions during shutdown: {error}\n"
        ));
    }
    state.agents.freeze();
    state.persist_automations();
    let panes: Vec<Arc<PaneHandle>> = state
        .inner
        .read()
        .unwrap()
        .panes
        .values()
        .cloned()
        .collect();
    for pane in panes {
        pane.close();
    }
    let _ = std::fs::remove_file(server_file(&root));
    #[cfg(unix)]
    let _ = std::fs::remove_file(root.join("control.sock"));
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

pub async fn start_detached(root: &Path) -> Result<u32> {
    start_detached_with_listen(root, ListenOptions::default()).await
}

pub async fn start_detached_with_listen(root: &Path, listen: ListenOptions) -> Result<u32> {
    start_detached_with_node(root, listen, NodeOptions::default()).await
}

pub async fn start_detached_with_node(
    root: &Path,
    listen: ListenOptions,
    node: NodeOptions,
) -> Result<u32> {
    start_detached_inner(root, listen, node, None).await
}

pub async fn start_detached_with_event_journal(
    root: &Path,
    listen: ListenOptions,
    event_journal: EventJournalOptions,
) -> Result<u32> {
    start_detached_with_node_and_event_journal(root, listen, NodeOptions::default(), event_journal)
        .await
}

pub async fn start_detached_with_node_and_event_journal(
    root: &Path,
    listen: ListenOptions,
    node: NodeOptions,
    event_journal: EventJournalOptions,
) -> Result<u32> {
    event_journal.validate().map_err(|error| eyre!(error))?;
    start_detached_inner(root, listen, node, Some(event_journal)).await
}

async fn start_detached_inner(
    root: &Path,
    listen: ListenOptions,
    node: NodeOptions,
    event_journal: Option<EventJournalOptions>,
) -> Result<u32> {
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
    if let Some(event_journal) = event_journal {
        command
            .arg("--event-journal-events")
            .arg(event_journal.capacity_events.to_string())
            .arg("--event-journal-bytes")
            .arg(event_journal.capacity_bytes.to_string());
    }
    if listen.tailscale_auth {
        command.arg("--tailscale-auth");
    }
    command
        .arg("--resize-policy")
        .arg(listen.resize_policy.as_str());
    if let Some(name) = node.name {
        command.arg("--node-name").arg(name);
    }
    for tag in node.tags {
        command.arg("--node-tag").arg(tag);
    }
    command
        .env("HYPERLATTICE_MUX_DETACHED", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(err));
    let child = command.spawn()?;
    Ok(child.id())
}

#[derive(Clone)]
struct Session {
    id: SessionId,
    label: Option<String>,
    windows: Vec<Window>,
    window_target_index: WindowTargetIndex,
    pane_window_index: hashbrown::HashMap<PaneId, usize>,
    active_window: usize,
    revision: u64,
    rows: u16,
    cols: u16,
    fixed_viewport: bool,
    viewport_update: Arc<Mutex<()>>,
}

impl Session {
    fn window_prefix_key(window: &WindowId) -> String {
        window
            .suffix()
            .chars()
            .filter(|ch| *ch != '-')
            .take(6)
            .collect()
    }

    fn index_window(&mut self, index: usize) {
        let window = &self.windows[index];
        let entries = [
            window.id.short().to_owned(),
            Self::window_prefix_key(&window.id),
        ];
        for key in entries {
            Inner::insert_indexed(&mut self.window_target_index, key, &index);
        }
        if let Some(label) = &window.label
            && label.len() == 6
        {
            Inner::insert_indexed(&mut self.window_target_index, label.clone(), &index);
        }
    }

    fn rebuild_window_target_index(&mut self) {
        self.window_target_index.clear();
        self.pane_window_index.clear();
        for index in 0..self.windows.len() {
            self.index_window(index);
            for pane in self.windows[index].layout.pane_ids() {
                // Match scan semantics: the lowest-positioned window wins when a
                // pane is duplicated across windows.
                self.pane_window_index.entry(pane).or_insert(index);
            }
        }
    }

    fn reindex_window_label(&mut self, index: usize, old: Option<String>, new: Option<String>) {
        if old == new {
            return;
        }
        if let Some(old) = old {
            Inner::remove_indexed(&mut self.window_target_index, &old, &index);
        }
        if let Some(new) = new
            && new.len() == 6
        {
            Inner::insert_indexed(&mut self.window_target_index, new, &index);
        }
    }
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

#[derive(Debug, Default)]
struct TitleStack {
    entries: Vec<SavedTitle>,
    used: usize,
}

impl TitleStack {
    fn allocate_entries(&mut self) {
        if self.entries.len() < TITLE_SLOTS {
            self.entries.resize_with(TITLE_SLOTS, SavedTitle::default);
        }
    }

    fn save(&mut self, position: u16, item: SavedTitle) {
        self.allocate_entries();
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
        self.allocate_entries();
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

type SharedClipboard = Arc<RwLock<ClipboardStore>>;

#[derive(Debug)]
struct ClipboardStore {
    data: Option<ClipboardData>,
    revision: u64,
}

impl Default for ClipboardStore {
    fn default() -> Self {
        Self {
            data: None,
            revision: 1,
        }
    }
}

#[derive(Clone, Debug)]
struct ClipboardData {
    selection: String,
    encoded: Arc<str>,
    byte_len: usize,
    paste_cache: Arc<Mutex<Option<(u8, bytes::Bytes)>>>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

fn clipboard_revision(data: Option<&ClipboardData>) -> u64 {
    let Some(data) = data else {
        return 1;
    };
    let mut revision = 0x9e3779b97f4a7c15_u64;
    revision = mux_list_mix_bytes(revision, data.selection.as_bytes());
    revision = mux_list_mix_u64(revision, data.byte_len as u64);
    revision = mux_list_mix_u64(
        revision,
        data.updated_at.timestamp_nanos_opt().unwrap_or_default() as u64,
    );
    mux_list_mix_bytes(revision, data.encoded.as_bytes())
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
#[derive(Default)]
struct TitleState {
    title: Option<Option<Vec<u8>>>,
    window_title: Option<Vec<u8>>,
    icon_title: Option<Vec<u8>>,
    stack: TitleStack,
}

#[derive(Default)]
struct ProgramStatusState {
    records: BTreeMap<String, crate::model::ProgramStatusRecord>,
    updates: BTreeMap<String, u64>,
    next_update: u64,
    changed: bool,
    reports: Vec<crate::model::ProgramStatusRecord>,
    activity_records: Vec<Option<crate::model::ProgramStatusRecord>>,
}

struct PaneCallbacks {
    replies: Vec<u8>,
    reply_chunks: Vec<bytes::Bytes>,
    title_state: Option<Box<TitleState>>,
    resize: Option<(u16, u16)>,
    clipboard: SharedClipboard,
    copied: Option<(String, usize)>,
    program_status: Option<Box<ProgramStatusState>>,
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
            title_state: None,
            resize: None,
            clipboard,
            copied: None,
            reply_chunks: Vec::new(),
            program_status: None,
        }
    }

    fn title_state_mut(&mut self) -> &mut TitleState {
        self.title_state.get_or_insert_with(Box::default)
    }

    fn take_title(&mut self) -> Option<Option<Vec<u8>>> {
        self.title_state.as_mut()?.title.take()
    }

    fn current_icon_title_part(&self) -> TitlePart {
        self.title_state.as_ref().map_or(TitlePart::Unset, |state| {
            TitlePart::current(&state.icon_title)
        })
    }

    fn current_window_title_part(&self) -> TitlePart {
        self.title_state.as_ref().map_or(TitlePart::Unset, |state| {
            TitlePart::current(&state.window_title)
        })
    }

    #[cfg(test)]
    fn title(&self) -> Option<Option<Vec<u8>>> {
        self.title_state.as_ref()?.title.clone()
    }

    fn program_records(&self) -> &BTreeMap<String, crate::model::ProgramStatusRecord> {
        static EMPTY: BTreeMap<String, crate::model::ProgramStatusRecord> = BTreeMap::new();
        self.program_status
            .as_deref()
            .map_or(&EMPTY, |state| &state.records)
    }

    fn note_program_records_changed(&mut self) {
        let Some(state) = self.program_status.as_deref_mut() else {
            return;
        };
        if state.activity_records.len() >= 256 {
            state.activity_records.remove(0);
        }
        state
            .activity_records
            .push(effective_program_record(&state.records).cloned());
    }

    fn clear_transient_program_records(&mut self) {
        let Some(state) = self.program_status.as_deref_mut() else {
            return;
        };
        let before = state.records.len();
        state.records.retain(|_, record| {
            !matches!(
                record.state,
                crate::model::ProgramState::Working | crate::model::ProgramState::Blocked
            )
        });
        state.updates.retain(|id, _| state.records.contains_key(id));
        if before != state.records.len() {
            state.changed = true;
            self.note_program_records_changed();
        }
    }

    fn clear_program_record_tree(&mut self, id: &str) {
        let Some(state) = self.program_status.as_deref_mut() else {
            return;
        };
        let before = state.records.len();
        if id.is_empty() {
            state.records.clear();
            state.updates.clear();
        } else {
            let prefix = format!("{id}/");
            state
                .records
                .retain(|key, _| key != id && !key.starts_with(&prefix));
            state
                .updates
                .retain(|key, _| key != id && !key.starts_with(&prefix));
        }
        if before != state.records.len() {
            state.changed = true;
            self.note_program_records_changed();
        }
    }

    fn insert_program_record(&mut self, record: crate::model::ProgramStatusRecord) {
        let id = record.id.clone();
        let state = self.program_status.get_or_insert_with(Box::default);
        if !state.records.contains_key(&id)
            && state.records.len() >= 256
            && let Some((evict, _)) = state
                .updates
                .iter()
                .min_by_key(|(_, updated)| *updated)
                .map(|(id, updated)| (id.clone(), *updated))
        {
            state.records.remove(&evict);
            state.updates.remove(&evict);
        }
        let changed = state.records.get(&id) != Some(&record);
        state.changed |= changed;
        if changed {
            if state.reports.len() >= 256 {
                state.reports.remove(0);
            }
            state.reports.push(record.clone());
        }
        state.records.insert(id.clone(), record);
        state.updates.insert(id, state.next_update);
        state.next_update = state.next_update.wrapping_add(1);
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
    fn visit_visible_rects<'a>(&'a self, area: Rect, mut visit: impl FnMut(&'a PaneId, Rect)) {
        if let Some(zoomed) = &self.zoomed {
            // A tiny unzoomed split can omit its second pane entirely.
            // Zoom projects the selected pane directly into the full area.
            visit(zoomed, area);
        } else {
            crate::model::visit_layout_rects(&self.layout, area, visit);
        }
    }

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
        Self::new(Arc::new(RwLock::new(ClipboardStore::default())))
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
                if let Some(title) = self
                    .title_state
                    .as_ref()
                    .and_then(|state| state.window_title.as_ref())
                {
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
                        self.current_icon_title_part()
                    } else {
                        TitlePart::Missing
                    },
                    window: if matches!(mode, 0 | 2) {
                        self.current_window_title_part()
                    } else {
                        TitlePart::Missing
                    },
                };
                self.title_state_mut().stack.save(position, item);
            } else if matches!(params, [[23], [0..=2]] | [[23], [0..=2], [0..=10]]) {
                let mode = params[1][0];
                let position = params
                    .get(2)
                    .and_then(|param| param.first())
                    .copied()
                    .unwrap_or(0);
                if let Some(item) = self.title_state_mut().stack.restore(position) {
                    if matches!(mode, 0 | 1) {
                        match item.icon {
                            TitlePart::Unset => self.title_state_mut().icon_title = None,
                            TitlePart::Value(icon) => {
                                self.title_state_mut().icon_title = Some(icon);
                            }
                            TitlePart::Missing => {}
                        }
                    }
                    if matches!(mode, 0 | 2) {
                        match item.window {
                            TitlePart::Unset => {
                                self.title_state_mut().window_title = None;
                                self.title_state_mut().title = Some(None);
                            }
                            TitlePart::Value(title) => {
                                self.title_state_mut().window_title = Some(title.clone());
                                self.title_state_mut().title = Some(Some(title));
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
        self.title_state_mut().icon_title = Some(icon_name.to_vec());
    }

    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        let state = self.title_state_mut();
        state.window_title = Some(title.to_vec());
        state.title = Some(Some(title.to_vec()));
    }

    fn resize(&mut self, screen: &mut vt100::Screen, request: (u16, u16)) {
        if request.0 == 0 || request.1 == 0 {
            return;
        }
        screen.set_size(request.0, request.1);
        self.resize = Some(request);
    }

    fn full_reset(&mut self, _: &mut vt100::Screen) {
        if self.program_records().is_empty() {
            return;
        }
        if let Some(state) = self.program_status.as_deref_mut() {
            state.changed = true;
            state.records.clear();
            state.updates.clear();
        }
        self.note_program_records_changed();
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
        let mut clipboard = self.clipboard.write().unwrap();
        clipboard.revision = clipboard_revision(Some(&data));
        clipboard.data = Some(data);
        self.copied = Some((selection, byte_len));
    }

    fn paste_from_clipboard(&mut self, _: &mut vt100::Screen, ty: &[u8]) {
        let clipboard = self.clipboard.read().unwrap().data.clone();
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

struct FormattedRowsCache {
    dirty: u64,
    rows: u16,
    cols: u16,
    lines: Vec<bytes::Bytes>,
}

const STREAM_JOURNAL_BYTES: usize = 64 * 1024;

#[derive(Default)]
struct StreamJournal {
    chunks: VecDeque<StreamJournalChunk>,
    tail: bytes::BytesMut,
    start: u64,
    len: usize,
    front_skip: usize,
    enabled: bool,
}

std::thread_local! {
    static OUTPUT_ZSTD_DECOMPRESSOR: std::cell::RefCell<
        Option<zstd::bulk::Decompressor<'static>>,
    > = const { std::cell::RefCell::new(None) };
}

fn decode_stream_journal_zstd(bytes: &[u8], len: usize) -> Option<Vec<u8>> {
    OUTPUT_ZSTD_DECOMPRESSOR.with(|decompressor| {
        let mut decompressor = decompressor.borrow_mut();
        if decompressor.is_none() {
            *decompressor = zstd::bulk::Decompressor::new().ok();
        }
        wire::decode_zstd_frame_with(decompressor.as_mut()?, bytes, len)
    })
}

enum StreamJournalChunk {
    Raw(Bytes),
    Compressed { bytes: Bytes, len: usize },
}

impl StreamJournalChunk {
    fn len(&self) -> usize {
        match self {
            Self::Raw(bytes) => bytes.len(),
            Self::Compressed { len, .. } => *len,
        }
    }

    fn compressed(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 2048 {
            return None;
        }
        with_compressed_zstd_block(bytes, OUTPUT_ZSTD_COMPRESSION_LEVEL, |compressed| {
            (compressed.len() * 4 < bytes.len() * 3).then(|| Self::Compressed {
                bytes: Bytes::copy_from_slice(compressed),
                len: bytes.len(),
            })
        })
        .flatten()
    }

    fn bytes_after(&self, skip: usize) -> Option<Bytes> {
        match self {
            Self::Raw(bytes) => (skip < bytes.len()).then(|| bytes.slice(skip..)),
            Self::Compressed { bytes, len } => {
                if skip >= *len {
                    return None;
                }
                decode_stream_journal_zstd(bytes, *len)
                    .map(|decoded| Bytes::from(decoded).slice(skip..))
            }
        }
    }
}

impl StreamJournal {
    fn enable(&mut self, start: u64) {
        if !self.enabled {
            self.enabled = true;
            self.start = start;
        }
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn flush_tail(&mut self) {
        if !self.tail.is_empty() {
            let chunk = StreamJournalChunk::compressed(&self.tail)
                .unwrap_or_else(|| StreamJournalChunk::Raw(self.tail.split().freeze()));
            self.tail.clear();
            self.chunks.push_back(chunk);
        }
    }

    fn push(&mut self, start: u64, bytes: &[u8]) {
        const INLINE_CHUNK_BYTES: usize = 1024;
        const TAIL_BLOCK_BYTES: usize = 4096;

        if !self.enabled || bytes.is_empty() {
            return;
        }
        let len = bytes.len();
        if self.len == 0 {
            self.start = start;
        } else if self.start + self.len as u64 != start {
            self.chunks.clear();
            self.tail.clear();
            self.len = 0;
            self.front_skip = 0;
            self.start = start;
        }
        if len < INLINE_CHUNK_BYTES {
            self.tail.extend_from_slice(bytes);
            if self.tail.len() >= TAIL_BLOCK_BYTES {
                self.flush_tail();
            }
        } else {
            self.flush_tail();
            let chunk = StreamJournalChunk::compressed(bytes)
                .unwrap_or_else(|| StreamJournalChunk::Raw(Bytes::copy_from_slice(bytes)));
            self.chunks.push_back(chunk);
        }
        self.len += len;
        if self.len <= STREAM_JOURNAL_BYTES {
            return;
        }
        let excess = self.len - STREAM_JOURNAL_BYTES;
        self.len -= excess;
        self.start += excess as u64;
        let mut skip = self.front_skip + excess;
        while let Some(front) = self.chunks.front() {
            let front_len = front.len();
            if front_len > skip {
                break;
            }
            skip -= front_len;
            self.chunks.pop_front();
        }
        if self.chunks.is_empty() {
            self.front_skip = 0;
            let drop_len = skip.min(self.tail.len());
            let _ = self.tail.split_to(drop_len);
        } else {
            self.front_skip = skip;
        }
    }

    fn available_from(&self, end: u64) -> u64 {
        if self.len == 0 { end } else { self.start }
    }

    fn parts_after(&self, after: u64) -> Vec<Bytes> {
        let mut skip = after
            .saturating_sub(self.start)
            .saturating_add(self.front_skip as u64);
        let mut parts = Vec::new();
        for chunk in &self.chunks {
            let chunk_len = chunk.len() as u64;
            if skip >= chunk_len {
                skip -= chunk_len;
                continue;
            }
            let index = skip as usize;
            skip = 0;
            if let Some(bytes) = chunk.bytes_after(index) {
                parts.push(bytes);
            }
        }
        if !self.tail.is_empty() {
            let tail_len = self.tail.len() as u64;
            if skip < tail_len {
                parts.push(Bytes::copy_from_slice(&self.tail[skip as usize..]));
            }
        }
        parts
    }
}

struct PaneCore {
    parser: vt100::Parser<PaneCallbacks>,
    status: PaneStatus,
    rows: u16,
    cols: u16,
    output_bytes: u64,
    title: Option<Box<str>>,
    formatted_rows: Option<Box<FormattedRowsCache>>,
    last_output_at: Instant,
    output_generation: u64,
    idle_reported: bool,
    last_activity: crate::model::PaneActivity,
    pending_activity_events: Vec<(crate::model::PaneActivity, crate::model::PaneActivity)>,
    detect: crate::detect::PaneDetector,
    completion: crate::agents::Completion,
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
    let state = callbacks.program_status.as_deref_mut()?;
    if !std::mem::take(&mut state.changed) {
        return None;
    }
    Some(ProgramStatusChange {
        records: program_records_with_inherited_apps(&state.records),
        reports: std::mem::take(&mut state.reports),
        activity_records: std::mem::take(&mut state.activity_records),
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
    if let Some(activity) = crate::detect::detected_activity(core.detect.state()) {
        return activity;
    }
    if core.last_output_at.elapsed() >= idle_timeout {
        crate::model::PaneActivity::Idle
    } else {
        crate::model::PaneActivity::Running
    }
}

fn visible_program_records(core: &PaneCore) -> Vec<crate::model::ProgramStatusRecord> {
    let records = core.parser.callbacks().program_records();
    if records.is_empty() && matches!(core.status, PaneStatus::Running) {
        return core.detect.record().into_iter().collect();
    }
    program_records_with_inherited_apps(records)
}

fn detect_pane_locked(
    state: &ServerState,
    pane: &PaneHandle,
    core: &mut PaneCore,
) -> Option<Duration> {
    if !matches!(core.status, PaneStatus::Running)
        || !core.parser.callbacks().program_records().is_empty()
    {
        core.detect.suspend();
        return None;
    }
    let manifests = state.agents.manifests();
    let quiet = core.last_output_at.elapsed();
    let PaneCore {
        detect,
        parser,
        title,
        ..
    } = core;
    detect.run(
        &manifests,
        &pane.command.argv,
        title.as_deref(),
        Instant::now(),
        quiet,
        || crate::detect::snapshot_from_screen(parser.screen()),
    )
}

fn schedule_pane_detection(state: &Arc<ServerState>, pane: &Arc<PaneHandle>, delay: Duration) {
    let Some(runtime) = &state.runtime else {
        pane.core.lock().unwrap().detect.timer_fired();
        return;
    };
    let state = Arc::downgrade(state);
    let pane = Arc::clone(pane);
    runtime.spawn(async move {
        tokio::time::sleep(delay).await;
        if let Some(state) = state.upgrade() {
            detect_pane_now(&state, &pane, true);
        }
    });
}

fn detect_pane_now(state: &Arc<ServerState>, pane: &Arc<PaneHandle>, from_timer: bool) {
    let recheck = {
        let mut core = pane.core.lock().unwrap();
        if from_timer && !core.detect.timer_fired() {
            None
        } else {
            detect_pane_locked(state, pane, &mut core)
        }
    };
    if let Some(delay) = recheck {
        schedule_pane_detection(state, pane, delay);
    }
    update_pane_activity(state, pane);
}

fn raw_pane_activity(core: &PaneCore, idle_timeout: Duration) -> crate::model::PaneActivity {
    let record = effective_program_record(core.parser.callbacks().program_records());
    pane_activity_with_record(core, idle_timeout, record)
}

fn pane_activity(core: &PaneCore, idle_timeout: Duration) -> crate::model::PaneActivity {
    core.completion
        .effective(raw_pane_activity(core, idle_timeout))
}

fn pane_heuristic_idle(core: &PaneCore, idle_timeout: Duration) -> bool {
    matches!(core.status, PaneStatus::Running)
        && effective_program_record(core.parser.callbacks().program_records()).is_none()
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
    let named = core.detect.name().is_some();
    for record in activity_records {
        let raw = pane_activity_with_record(&core, state.idle_timeout, record.as_ref());
        let activity = core.completion.observe(raw, named);
        queued |= queue_activity_transition(&mut core, activity);
    }
    let raw = raw_pane_activity(&core, state.idle_timeout);
    let activity = core.completion.observe(raw, named);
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

const PTY_READ_BYTES: usize = if cfg!(target_os = "macos") {
    1024
} else {
    256 * 1024
};
const OUTPUT_BATCH_BYTES: usize = 64 * 1024;
const OUTPUT_BATCH_IDLE: std::time::Duration = std::time::Duration::from_micros(250);
const OUTPUT_BATCH_RETAIN_BYTES: usize = 4 * 1024;

#[derive(Default)]
struct OutputBatchState {
    pending: Vec<u8>,
    pending_offset: Option<u64>,
    flush_at: Option<std::time::Instant>,
    last_write: Option<std::time::Instant>,
}

#[derive(Default)]
struct OutputSerialization {
    batch: Option<Box<OutputBatchState>>,
}

impl OutputSerialization {
    fn batch_mut(&mut self) -> &mut OutputBatchState {
        self.batch.get_or_insert_with(Box::default)
    }
}

struct PaneMutex<T>(parking_lot::Mutex<T>);

impl<T> PaneMutex<T> {
    fn new(value: T) -> Self {
        Self(parking_lot::Mutex::new(value))
    }

    fn lock(&self) -> std::sync::LockResult<parking_lot::MutexGuard<'_, T>> {
        Ok(self.0.lock())
    }
}

#[derive(Clone)]
struct OutputSendTarget {
    sender: mpsc::Sender<Frame>,
    lz4: bool,
    zstd: bool,
    v2: bool,
}

struct OutputSubscriber {
    id: String,
    sender: mpsc::Sender<Frame>,
    lz4: bool,
    zstd: bool,
    v2: bool,
    v3: bool,
    rows: Option<u16>,
    cols: Option<u16>,
}

const OUTPUT_JOURNAL_BYTES: usize = 64 * 1024;
const OUTPUT_JOURNAL_BLOCKS: usize = 512;
const OUTPUT_JOURNAL_MAX_CATCHUP_BYTES: u64 = 1024 * 1024;
const OUTPUT_INCREMENTAL_COMPARE_BYTES: usize = 32 * 1024;

#[derive(Clone, Copy)]
enum OutputJournalEncoding {
    Raw,
    Lz4,
    Zstd,
}

struct OutputJournalBlock {
    offset: u64,
    len: usize,
    encoding: OutputJournalEncoding,
    payload: Bytes,
}

impl OutputJournalBlock {
    fn decode(&self) -> Option<Vec<u8>> {
        let bytes = &self.payload;
        let decoded = match self.encoding {
            OutputJournalEncoding::Raw => bytes.to_vec(),
            OutputJournalEncoding::Lz4 => lz4_flex::block::decompress_size_prepended(bytes).ok()?,
            OutputJournalEncoding::Zstd => {
                wire::decode_zstd_frame(bytes, wire::MAX_OUTPUT_V2_UNCOMPRESSED)?
            }
        };
        (decoded.len() == self.len).then_some(decoded)
    }
}

struct OutputJournal {
    blocks: VecDeque<OutputJournalBlock>,
    bytes: usize,
}

impl OutputJournal {
    fn new() -> Self {
        Self {
            blocks: VecDeque::new(),
            bytes: 0,
        }
    }

    fn clear(&mut self) {
        self.blocks.clear();
        self.bytes = 0;
    }

    fn insert(&mut self, offset: u64, len: usize, encoding: OutputJournalEncoding, payload: Bytes) {
        let payload_bytes = payload.len();
        if payload_bytes > OUTPUT_JOURNAL_BYTES {
            self.blocks.clear();
            self.bytes = 0;
            return;
        }
        while (self.bytes + payload_bytes > OUTPUT_JOURNAL_BYTES
            || self.blocks.len() >= OUTPUT_JOURNAL_BLOCKS)
            && let Some(block) = self.blocks.pop_front()
        {
            self.bytes -= block.payload.len();
        }
        self.bytes += payload_bytes;
        self.blocks.push_back(OutputJournalBlock {
            offset,
            len,
            encoding,
            payload,
        });
    }

    fn bytes_since(&self, since: u64, current: u64) -> Option<Vec<u8>> {
        if since == current {
            return Some(Vec::new());
        }
        if since > current || current - since > OUTPUT_JOURNAL_MAX_CATCHUP_BYTES {
            return None;
        }
        let first = self.blocks.front()?;
        if first.offset > since {
            return None;
        }
        let mut expected = since;
        let mut output = Vec::with_capacity((current - since) as usize);
        for block in &self.blocks {
            let end = block.offset + block.len as u64;
            if end <= expected {
                continue;
            }
            if block.offset > expected {
                return None;
            }
            let decoded = block.decode()?;
            let overlap = usize::try_from(expected - block.offset).ok()?;
            if overlap >= decoded.len() {
                continue;
            }
            let bytes = &decoded[overlap..];
            output.extend_from_slice(bytes);
            expected += bytes.len() as u64;
            if expected == current {
                return Some(output);
            }
        }
        (expected == current).then_some(output)
    }
}

struct PaneInput {
    sender: std::sync::mpsc::SyncSender<bytes::Bytes>,
    receiver: Option<std::sync::mpsc::Receiver<bytes::Bytes>>,
    writer: Option<Box<dyn std::io::Write + Send>>,
}

impl PaneInput {
    fn new(writer: Box<dyn std::io::Write + Send>) -> Self {
        let (sender, receiver) = std::sync::mpsc::sync_channel(64);
        Self {
            sender,
            receiver: Some(receiver),
            writer: Some(writer),
        }
    }

    fn send(&mut self, bytes: bytes::Bytes) -> std::result::Result<(), ()> {
        if self.receiver.is_some() {
            let receiver = self.receiver.take().unwrap();
            let writer = self.writer.take().unwrap();
            let pending = Arc::new(Mutex::new(Some((receiver, writer))));
            let thread_pending = Arc::clone(&pending);
            if std::thread::Builder::new()
                .spawn(move || {
                    let Some((receiver, mut writer)) = thread_pending.lock().unwrap().take() else {
                        return;
                    };
                    drop(thread_pending);
                    for bytes in receiver {
                        if writer
                            .write_all(&bytes)
                            .and_then(|()| writer.flush())
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .is_err()
            {
                let Some((receiver, writer)) = pending.lock().unwrap().take() else {
                    return Err(());
                };
                self.receiver = Some(receiver);
                self.writer = Some(writer);
                return Err(());
            }
        }
        self.sender.try_send(bytes).map_err(|_| ())
    }
}

struct PaneHandle {
    id: PaneId,
    session: PaneMutex<SessionId>,
    label: PaneMutex<Option<String>>,
    cwd: Option<String>,
    pid: Option<u32>,
    command: CommandSpec,
    keep_open: bool,
    resume: bool,
    scrollback: Option<usize>,
    core: PaneMutex<PaneCore>,
    input: PaneMutex<Option<PaneInput>>,
    master: PaneMutex<Option<Box<dyn MasterPty + Send>>>,
    killer: PaneMutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
    input_locked: AtomicBool,
    dirty: AtomicU64,
    activity_events_ready: AtomicBool,
    activity_publish_lock: PaneMutex<()>,
    snapshot_epoch: Arc<AtomicU64>,
    output_lock: PaneMutex<OutputSerialization>,
    output_subscribers: PaneMutex<Vec<OutputSubscriber>>,
    output_subscriber_count: AtomicUsize,
    output_batch_pending: AtomicBool,
    output_flush_scheduled: AtomicBool,
    output_pooled: AtomicBool,
    stream_journal: PaneMutex<StreamJournal>,
    output_journal: Mutex<OutputJournal>,
    output_offset: AtomicU64,
    active_panes: Arc<AtomicUsize>,
    active_counted: AtomicBool,
}

const OUTPUT_COMPRESSION_MIN_BYTES: usize = 64;
const OUTPUT_ZSTD_MIN_BYTES: usize = 4096;
const OUTPUT_ZSTD_COMPRESSION_LEVEL: i32 = 1;

const OUTPUT_COMPRESSION_POOL_WORKERS: usize = 4;
const OUTPUT_COMPRESSION_SCRATCH_KEEP_BYTES: usize = 80 * 1024;

struct OutputLz4Worker {
    table: lz4_flex::block::CompressTable,
    scratch: Vec<u8>,
}

fn output_lz4_pool() -> &'static Mutex<Vec<OutputLz4Worker>> {
    static POOL: std::sync::OnceLock<Mutex<Vec<OutputLz4Worker>>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

fn with_compressed_block<T>(bytes: &[u8], use_compressed: impl FnOnce(&[u8]) -> T) -> Option<T> {
    if bytes.len() < OUTPUT_COMPRESSION_MIN_BYTES {
        return None;
    }
    let mut worker = output_lz4_pool()
        .lock()
        .unwrap()
        .pop()
        .unwrap_or_else(|| OutputLz4Worker {
            table: lz4_flex::block::CompressTable::default(),
            scratch: Vec::new(),
        });
    let required = 4 + lz4_flex::block::get_maximum_output_size(bytes.len());
    if worker.scratch.len() < required {
        worker.scratch.resize(required, 0);
    }
    worker.scratch[..4].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
    let compressed_len = lz4_flex::block::compress_into_with_table(
        bytes,
        &mut worker.scratch[4..required],
        &mut worker.table,
    )
    .ok()?;
    let compressed_len = compressed_len + 4;
    let result =
        (compressed_len < bytes.len()).then(|| use_compressed(&worker.scratch[..compressed_len]));
    worker.scratch.clear();
    if worker.scratch.capacity() > OUTPUT_COMPRESSION_SCRATCH_KEEP_BYTES {
        worker
            .scratch
            .shrink_to(OUTPUT_COMPRESSION_SCRATCH_KEEP_BYTES);
    }
    let mut pool = output_lz4_pool().lock().unwrap();
    if pool.len() < OUTPUT_COMPRESSION_POOL_WORKERS {
        pool.push(worker);
    }
    result
}

struct OutputZstdWorker {
    compressor: zstd::bulk::Compressor<'static>,
    compression_level: i32,
    scratch: Vec<u8>,
}

impl OutputZstdWorker {
    fn new() -> Option<Self> {
        let mut compressor = zstd::bulk::Compressor::new(1).ok()?;
        compressor
            .set_parameter(zstd::zstd_safe::CParameter::WindowLog(16))
            .ok()?;
        Some(Self {
            compressor,
            compression_level: 1,
            scratch: Vec::new(),
        })
    }
}

fn output_zstd_pool() -> &'static Mutex<Vec<OutputZstdWorker>> {
    static POOL: std::sync::OnceLock<Mutex<Vec<OutputZstdWorker>>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::new()))
}

fn with_compressed_zstd_block<T>(
    bytes: &[u8],
    compression_level: i32,
    use_compressed: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    if bytes.len() < OUTPUT_COMPRESSION_MIN_BYTES {
        return None;
    }
    let mut worker = output_zstd_pool()
        .lock()
        .unwrap()
        .pop()
        .or_else(OutputZstdWorker::new)?;
    if worker.compression_level != compression_level {
        worker
            .compressor
            .set_parameter(zstd::zstd_safe::CParameter::CompressionLevel(
                compression_level,
            ))
            .ok()?;
        worker
            .compressor
            .set_parameter(zstd::zstd_safe::CParameter::WindowLog(16))
            .ok()?;
        worker.compression_level = compression_level;
    }
    worker.scratch.clear();
    worker
        .scratch
        .reserve(zstd::zstd_safe::compress_bound(bytes.len()));
    worker
        .compressor
        .compress_to_buffer(bytes, &mut worker.scratch)
        .ok()?;
    let result = (worker.scratch.len() < bytes.len()).then(|| use_compressed(&worker.scratch));
    worker.scratch.clear();
    if worker.scratch.capacity() > OUTPUT_COMPRESSION_SCRATCH_KEEP_BYTES {
        worker
            .scratch
            .shrink_to(OUTPUT_COMPRESSION_SCRATCH_KEEP_BYTES);
    }
    let mut pool = output_zstd_pool().lock().unwrap();
    if pool.len() < OUTPUT_COMPRESSION_POOL_WORKERS {
        pool.push(worker);
    }
    result
}

fn compressed_output_frame(kind: u8, payload: &Bytes, fallback: &Frame) -> Frame {
    with_compressed_block(payload, |compressed| Frame {
        kind,
        payload: Bytes::copy_from_slice(compressed),
    })
    .unwrap_or_else(|| fallback.clone())
}

#[derive(Clone, Copy)]
enum OutputCompression {
    Lz4,
    Zstd,
}

fn encode_output_seq_payload(pane: &PaneId, offset: u64, bytes: &[u8], v3: bool) -> Bytes {
    if v3 {
        wire::encode_output_stream(wire::output_stream_id(pane.as_str()), offset, bytes)
    } else {
        wire::encode_output_seq(pane, offset, bytes)
    }
}

fn compressed_output_seq_frame(
    pane: &PaneId,
    offset: u64,
    bytes: &[u8],
    codec: OutputCompression,
    v3: bool,
) -> Option<Frame> {
    if bytes.is_empty() {
        return None;
    }
    match codec {
        OutputCompression::Lz4 => with_compressed_block(bytes, |compressed| Frame {
            kind: if v3 {
                wire::FRAME_OUTPUT_V3_LZ4
            } else {
                wire::FRAME_OUTPUT_V2_LZ4
            },
            payload: encode_output_seq_payload(pane, offset, compressed, v3),
        }),
        OutputCompression::Zstd => {
            with_compressed_zstd_block(bytes, OUTPUT_ZSTD_COMPRESSION_LEVEL, |compressed| Frame {
                kind: if v3 {
                    wire::FRAME_OUTPUT_V3_ZSTD
                } else {
                    wire::FRAME_OUTPUT_V2_ZSTD
                },
                payload: encode_output_seq_payload(pane, offset, compressed, v3),
            })
        }
    }
}

impl PaneHandle {
    fn session_id(&self) -> SessionId {
        self.session.lock().unwrap().clone()
    }

    fn activate(&self) {
        let core = self.core.lock().unwrap();
        if matches!(core.status, PaneStatus::Running)
            && !self.active_counted.swap(true, Ordering::Relaxed)
        {
            self.active_panes.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn deactivate(&self) {
        if self.active_counted.swap(false, Ordering::Relaxed) {
            self.active_panes.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn info(&self, idle_timeout: Duration, window: Option<WindowId>) -> PaneInfo {
        self.info_with_session(idle_timeout, self.session_id(), window)
    }

    fn info_with_session(
        &self,
        idle_timeout: Duration,
        session: SessionId,
        window: Option<WindowId>,
    ) -> PaneInfo {
        let core = self.core.lock().unwrap();
        PaneInfo {
            id: self.id.clone(),
            session,
            window,
            label: self.label.lock().unwrap().clone(),
            status: core.status.clone(),
            activity: pane_activity(&core, idle_timeout),
            program_records: visible_program_records(&core),
            rows: core.rows,
            cols: core.cols,
            output_bytes: core.output_bytes,
            pid: self.pid,
            cwd: self.cwd.clone(),
            command: self.command.argv.clone(),
            title: core.title.as_deref().map(str::to_owned),
            input_locked: self.input_locked.load(Ordering::Relaxed),
            output_subscribers: self.subscriber_count(),
            agent_name: core.detect.name().map(str::to_owned),
        }
    }

    fn activity_info_with_session(
        &self,
        idle_timeout: Duration,
        session: SessionId,
        window: Option<WindowId>,
    ) -> PaneActivityInfo {
        let core = self.core.lock().unwrap();
        PaneActivityInfo {
            id: self.id.clone(),
            session,
            window,
            status: core.status.clone(),
            activity: pane_activity(&core, idle_timeout),
            program_records: visible_program_records(&core),
            agent_name: core.detect.name().map(str::to_owned),
        }
    }

    fn queue_input(&self, bytes: bytes::Bytes) -> Result<()> {
        let mut input = self.input.lock().unwrap();
        let Some(input) = input.as_mut() else {
            bail!("pane {} is closed", self.id);
        };
        input
            .send(bytes)
            .map_err(|_| eyre!("pane {} input queue is full or closed", self.id))
    }

    fn write_input(&self, bytes: bytes::Bytes) -> Result<()> {
        if self.input_locked.load(Ordering::Relaxed) {
            bail!("pane {} input is locked", self.id);
        }
        self.queue_input(bytes)
    }

    fn write_terminal_reply(&self, bytes: bytes::Bytes) -> Result<()> {
        self.queue_input(bytes)
    }

    fn queue_output_locked(&self, bytes: &[u8], output: &mut OutputSerialization) {
        let offset = self
            .output_offset
            .fetch_add(bytes.len() as u64, Ordering::SeqCst);
        if self.output_subscriber_count.load(Ordering::Relaxed) == 0
            && !self.stream_journal.lock().unwrap().enabled
        {
            return;
        }
        let mut publish_direct = false;
        let first_chunk;
        {
            let batch = output.batch_mut();
            first_chunk = batch.pending.is_empty();
            let now = std::time::Instant::now();
            if first_chunk {
                batch.pending_offset = Some(offset);
                batch.flush_at = Some(now + OUTPUT_BATCH_IDLE);
            }
            let continuation = batch
                .last_write
                .is_some_and(|last_write| now.duration_since(last_write) < OUTPUT_BATCH_IDLE);
            batch.last_write = Some(now);
            if first_chunk && (!continuation || bytes.len() >= OUTPUT_BATCH_BYTES) {
                publish_direct = true;
            } else {
                batch.pending.extend_from_slice(bytes);
                if batch.pending.len() >= OUTPUT_BATCH_BYTES {
                    let pending_offset = batch.pending_offset.unwrap_or(offset);
                    self.publish_output_locked(&batch.pending, pending_offset);
                    batch.pending.clear();
                    batch.pending_offset = None;
                    batch.flush_at = None;
                    self.output_batch_pending.store(false, Ordering::Release);
                } else {
                    self.output_batch_pending.store(true, Ordering::Release);
                }
            }
        }
        if publish_direct {
            self.publish_output_locked(bytes, offset);
        }
    }

    fn flush_output_batch_locked(&self, output: &mut OutputSerialization) {
        let mut release_batch = false;
        if let Some(batch) = output.batch.as_deref_mut() {
            if let Some(offset) = batch.pending_offset
                && !batch.pending.is_empty()
            {
                self.publish_output_locked(&batch.pending, offset);
                batch.pending.clear();
                batch.pending_offset = None;
                batch.flush_at = None;
            }
            release_batch = batch.pending.capacity() > OUTPUT_BATCH_RETAIN_BYTES;
        }
        if release_batch {
            output.batch = None;
        }
        self.output_batch_pending.store(false, Ordering::Release);
    }

    fn subscriber_count(&self) -> u32 {
        let mut subscribers = self.output_subscribers.lock().unwrap();
        subscribers.retain(|subscriber| !subscriber.sender.is_closed());
        self.output_subscriber_count
            .store(subscribers.len(), Ordering::Relaxed);
        u32::try_from(subscribers.len()).unwrap_or(u32::MAX)
    }

    fn subscribe_output(&self, mut outgoing: OutputSubscriber) {
        self.stream_journal
            .lock()
            .unwrap()
            .enable(self.output_offset.load(Ordering::SeqCst));
        let mut subscribers = self.output_subscribers.lock().unwrap();
        if let Some(existing) = subscribers
            .iter()
            .find(|subscriber| subscriber.id == outgoing.id)
        {
            if outgoing.rows.is_none() {
                outgoing.rows = existing.rows;
            }
            if outgoing.cols.is_none() {
                outgoing.cols = existing.cols;
            }
        }
        subscribers
            .retain(|subscriber| !subscriber.sender.is_closed() && subscriber.id != outgoing.id);
        subscribers.push(outgoing);
        self.output_subscriber_count
            .store(subscribers.len(), Ordering::Relaxed);
    }

    fn note_client_size(&self, client: &str, rows: u16, cols: u16) -> (u16, u16) {
        let mut subscribers = self.output_subscribers.lock().unwrap();
        subscribers.retain(|subscriber| !subscriber.sender.is_closed());
        for subscriber in subscribers.iter_mut() {
            if subscriber.id == client {
                subscriber.rows = Some(rows);
                subscriber.cols = Some(cols);
            }
        }
        let mut smallest = (rows, cols);
        for subscriber in subscribers.iter() {
            if let (Some(rows), Some(cols)) = (subscriber.rows, subscriber.cols) {
                smallest.0 = smallest.0.min(rows);
                smallest.1 = smallest.1.min(cols);
            }
        }
        smallest
    }

    fn remove_output_client(&self, client: &str) -> bool {
        let mut subscribers = self.output_subscribers.lock().unwrap();
        let before = subscribers.len();
        subscribers.retain(|subscriber| subscriber.id != client);
        before != subscribers.len()
    }

    fn smallest_subscribed_size(&self) -> Option<(u16, u16)> {
        let mut subscribers = self.output_subscribers.lock().unwrap();
        subscribers.retain(|subscriber| !subscriber.sender.is_closed());
        let mut smallest = None::<(u16, u16)>;
        for subscriber in subscribers.iter() {
            if let (Some(rows), Some(cols)) = (subscriber.rows, subscriber.cols) {
                smallest = Some(match smallest {
                    Some((min_rows, min_cols)) => (min_rows.min(rows), min_cols.min(cols)),
                    None => (rows, cols),
                });
            }
        }
        smallest
    }

    fn resize_for_client(
        &self,
        policy: ResizePolicy,
        client: &str,
        rows: u16,
        cols: u16,
    ) -> Result<()> {
        let target = self.client_resize_target(policy, client, rows, cols);
        self.resize(target.0, target.1)
    }

    fn resize_for_client_locked(
        &self,
        policy: ResizePolicy,
        client: &str,
        rows: u16,
        cols: u16,
    ) -> Result<()> {
        let target = self.client_resize_target(policy, client, rows, cols);
        self.resize_locked(target.0, target.1)
    }

    fn client_resize_target(
        &self,
        policy: ResizePolicy,
        client: &str,
        rows: u16,
        cols: u16,
    ) -> (u16, u16) {
        let smallest = self.note_client_size(client, rows, cols);
        match policy {
            ResizePolicy::ActiveClient => (rows, cols),
            ResizePolicy::Smallest => smallest,
            ResizePolicy::Fixed => {
                let core = self.core.lock().unwrap();
                (core.rows, core.cols)
            }
        }
    }

    /// Sends terminal output to subscribers. Callers must hold `output_lock` so
    /// stream resynchronization cannot interleave a baseline with live output.
    fn publish_output_locked(&self, bytes: &[u8], offset: u64) {
        self.stream_journal.lock().unwrap().push(offset, bytes);
        let mut subscribers = self.output_subscribers.lock().unwrap();
        subscribers.retain(|subscriber| !subscriber.sender.is_closed());
        self.output_subscriber_count
            .store(subscribers.len(), Ordering::Relaxed);
        if subscribers.is_empty() {
            return;
        }
        let has_legacy = subscribers.iter().any(|subscriber| !subscriber.v2);
        let has_v2 = subscribers.iter().any(|subscriber| subscriber.v2);
        let legacy_frame = has_legacy.then(|| {
            let payload = wire::encode_output(&self.id, bytes);
            Frame {
                kind: wire::FRAME_OUTPUT,
                payload,
            }
        });
        let legacy_compressed = (legacy_frame.is_some()
            && !bytes.is_empty()
            && subscribers
                .iter()
                .any(|subscriber| !subscriber.v2 && subscriber.lz4))
        .then(|| {
            let frame = legacy_frame.as_ref().unwrap();
            compressed_output_frame(wire::FRAME_OUTPUT_LZ4, &frame.payload, frame)
        });
        let prefer_zstd = bytes.len() >= OUTPUT_ZSTD_MIN_BYTES;
        let use_v3 = has_v2
            && subscribers
                .iter()
                .filter(|subscriber| subscriber.v2)
                .all(|subscriber| subscriber.v3);
        let sequenced_zstd = (has_v2
            && !bytes.is_empty()
            && subscribers.iter().any(|subscriber| {
                subscriber.v2 && subscriber.zstd && (prefer_zstd || !subscriber.lz4)
            }))
        .then(|| {
            compressed_output_seq_frame(&self.id, offset, bytes, OutputCompression::Zstd, use_v3)
        })
        .flatten();
        let sequenced_lz4 = (has_v2
            && !bytes.is_empty()
            && subscribers.iter().any(|subscriber| {
                subscriber.v2 && subscriber.lz4 && !(subscriber.zstd && prefer_zstd)
            }))
        .then(|| {
            compressed_output_seq_frame(&self.id, offset, bytes, OutputCompression::Lz4, use_v3)
        })
        .flatten();
        let sequenced_frame_needed = has_v2
            && subscribers.iter().any(|subscriber| {
                if !subscriber.v2 {
                    return false;
                }
                let use_zstd = subscriber.zstd && (prefer_zstd || !subscriber.lz4);
                let use_lz4 = subscriber.lz4 && !use_zstd;
                if use_zstd {
                    sequenced_zstd.is_none()
                } else if use_lz4 {
                    sequenced_lz4.is_none()
                } else {
                    true
                }
            });
        let sequenced_frame = sequenced_frame_needed.then(|| Frame {
            kind: if use_v3 {
                wire::FRAME_OUTPUT_V3
            } else {
                wire::FRAME_OUTPUT_V2
            },
            payload: encode_output_seq_payload(&self.id, offset, bytes, use_v3),
        });
        if has_v2 && !bytes.is_empty() {
            let journal_frame = if let Some(frame) = &sequenced_zstd {
                Some((OutputJournalEncoding::Zstd, frame))
            } else if let Some(frame) = &sequenced_lz4 {
                Some((OutputJournalEncoding::Lz4, frame))
            } else {
                sequenced_frame
                    .as_ref()
                    .map(|frame| (OutputJournalEncoding::Raw, frame))
            };
            if let Some((encoding, frame)) = journal_frame {
                let content = if use_v3 {
                    wire::decode_output_stream(&frame.payload)
                        .map(|(_, frame_offset, bytes)| (frame_offset, bytes))
                } else {
                    wire::decode_output_seq(&frame.payload)
                        .map(|(_, frame_offset, bytes)| (frame_offset, bytes))
                };
                if let Some((frame_offset, content)) = content
                    && frame_offset == offset
                {
                    self.output_journal.lock().unwrap().insert(
                        offset,
                        bytes.len(),
                        encoding,
                        content,
                    );
                }
            }
        }
        let senders = subscribers
            .iter()
            .map(|subscriber| OutputSendTarget {
                sender: subscriber.sender.clone(),
                lz4: subscriber.lz4,
                zstd: subscriber.zstd,
                v2: subscriber.v2,
            })
            .collect::<Vec<_>>();
        drop(subscribers);
        for subscriber in senders {
            // Keep one bulk slot available so the lossless end-of-stream frame does not
            // block terminal output publication behind droppable data frames.
            if subscriber.v2 && !bytes.is_empty() && subscriber.sender.capacity() <= 1 {
                continue;
            }
            let frame = if subscriber.v2 {
                let use_zstd = subscriber.zstd && (prefer_zstd || !subscriber.lz4);
                let use_lz4 = subscriber.lz4 && !use_zstd;
                if use_zstd && let Some(frame) = &sequenced_zstd {
                    frame.clone()
                } else if use_lz4 && let Some(frame) = &sequenced_lz4 {
                    frame.clone()
                } else if let Some(frame) = &sequenced_frame {
                    frame.clone()
                } else {
                    continue;
                }
            } else if subscriber.lz4
                && let Some(frame) = &legacy_compressed
            {
                frame.clone()
            } else {
                legacy_frame.as_ref().unwrap().clone()
            };
            if subscriber.v2 && !bytes.is_empty() {
                let _ = subscriber.sender.try_send(frame);
            } else {
                let _ = subscriber.sender.blocking_send(frame);
            }
        }
        self.output_subscribers
            .lock()
            .unwrap()
            .retain(|subscriber| !subscriber.sender.is_closed());
    }

    fn mark_dirty(&self) {
        self.dirty.fetch_add(1, Ordering::SeqCst);
        self.snapshot_epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let output_guard = self.output_lock.lock().unwrap();
        let result = self.resize_locked(rows, cols);
        drop(output_guard);
        result
    }

    fn resize_locked(&self, rows: u16, cols: u16) -> Result<()> {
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
            self.output_journal.lock().unwrap().clear();
            self.dirty.fetch_add(1, Ordering::Relaxed);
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
        self.mark_dirty();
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
            self.deactivate();
        }
        self.mark_dirty();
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
    label: Option<String>,
}

type PaneTargetIndex = hashbrown::HashMap<String, smallvec::SmallVec<[PaneId; 1]>>;
type SessionTargetIndex = hashbrown::HashMap<String, smallvec::SmallVec<[SessionId; 1]>>;
type WindowTargetIndex = hashbrown::HashMap<String, smallvec::SmallVec<[usize; 1]>>;
type TombstoneTargetIndex = hashbrown::HashMap<String, smallvec::SmallVec<[String; 1]>>;

type CompletionWaiterEntries = Vec<(u64, oneshot::Sender<Option<i32>>)>;

#[derive(Clone, Copy)]
enum CompletionKind {
    Pane,
    Window,
    Session,
}

struct CompletionWaiterKey {
    kind: CompletionKind,
    target: String,
}

#[derive(Default)]
struct CompletionWaiters {
    pane: HashMap<String, CompletionWaiterEntries>,
    window: HashMap<String, CompletionWaiterEntries>,
    session: HashMap<String, CompletionWaiterEntries>,
}

impl CompletionWaiters {
    fn entries_mut(
        &mut self,
        kind: CompletionKind,
    ) -> &mut HashMap<String, CompletionWaiterEntries> {
        match kind {
            CompletionKind::Pane => &mut self.pane,
            CompletionKind::Window => &mut self.window,
            CompletionKind::Session => &mut self.session,
        }
    }
}

struct Inner {
    sessions: HashMap<SessionId, Session>,
    session_target_index: SessionTargetIndex,
    panes: HashMap<PaneId, Arc<PaneHandle>>,
    pane_stream_index: HashMap<u64, PaneId>,
    pane_target_index: PaneTargetIndex,
    tombstones: HashMap<String, Tombstone>,
    tombstone_target_index: TombstoneTargetIndex,
    next_tombstone: u64,
}

impl Inner {
    fn insert_indexed<T: Clone + PartialEq>(
        index: &mut hashbrown::HashMap<String, smallvec::SmallVec<[T; 1]>>,
        key: String,
        id: &T,
    ) {
        index.entry(key).or_default().push(id.clone());
    }

    fn remove_indexed<T: PartialEq>(
        index: &mut hashbrown::HashMap<String, smallvec::SmallVec<[T; 1]>>,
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
        self.pane_stream_index
            .insert(wire::output_stream_id(pane.id.as_str()), pane.id.clone());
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
        if let Some(label) = pane.label.lock().unwrap().clone()
            && label.len() == 6
        {
            Self::insert_indexed(&mut self.pane_target_index, label, &pane.id);
        }
    }

    fn unindex_pane(&mut self, pane: &PaneHandle) {
        self.pane_stream_index
            .remove(&wire::output_stream_id(pane.id.as_str()));
        Self::remove_indexed(&mut self.pane_target_index, pane.id.short(), &pane.id);
        let prefix = Self::pane_prefix_key(&pane.id);
        Self::remove_indexed(&mut self.pane_target_index, &prefix, &pane.id);
        if let Some(label) = pane.label.lock().unwrap().clone() {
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

    fn tombstone_keys(id: &str) -> (String, String) {
        let start = id.len().saturating_sub(6);
        let short = id[start..].to_owned();
        let suffix = id.split_once(':').map_or(id, |(_, suffix)| suffix);
        let prefix = suffix.chars().filter(|ch| *ch != '-').take(6).collect();
        (short, prefix)
    }

    fn unindex_tombstone(&mut self, id: &str) {
        let (short, prefix) = Self::tombstone_keys(id);
        Self::remove_indexed(&mut self.tombstone_target_index, &short, &id.to_owned());
        Self::remove_indexed(&mut self.tombstone_target_index, &prefix, &id.to_owned());
    }

    fn insert_tombstone(
        &mut self,
        id: String,
        kind: String,
        status: Option<i32>,
        label: Option<String>,
    ) {
        let sequence = self.next_tombstone;
        self.next_tombstone = self.next_tombstone.wrapping_add(1);
        let is_new = !self.tombstones.contains_key(&id);
        self.tombstones.insert(
            id.clone(),
            Tombstone {
                kind,
                status,
                sequence,
                label,
            },
        );
        if is_new {
            let (short, prefix) = Self::tombstone_keys(&id);
            Self::insert_indexed(&mut self.tombstone_target_index, short, &id);
            Self::insert_indexed(&mut self.tombstone_target_index, prefix, &id);
        }
        if self.tombstones.len() > 1024 {
            let mut sequences: Vec<_> = self
                .tombstones
                .values()
                .map(|tombstone| tombstone.sequence)
                .collect();
            sequences.select_nth_unstable(255);
            let cutoff = sequences[255];
            let mut evicted = 0;
            let mut evicted_ids = Vec::new();
            self.tombstones.retain(|id, tombstone| {
                if evicted < 256 && tombstone.sequence <= cutoff {
                    evicted += 1;
                    evicted_ids.push(id.clone());
                    false
                } else {
                    true
                }
            });
            for id in evicted_ids {
                self.unindex_tombstone(&id);
            }
        }
    }
}

type TailscaleIdentityEntry =
    Arc<tokio::sync::Mutex<Option<(std::time::Instant, std::result::Result<String, String>)>>>;

#[derive(Default)]
struct TailscaleIdentityCache {
    entries: Mutex<HashMap<std::net::IpAddr, TailscaleIdentityEntry>>,
}

impl TailscaleIdentityCache {
    fn entry(&self, ip: std::net::IpAddr) -> TailscaleIdentityEntry {
        let mut entries = self.entries.lock().unwrap();
        if let Some(entry) = entries.get(&ip) {
            return Arc::clone(entry);
        }
        if entries.len() >= 256 {
            entries.clear();
        }
        let entry = TailscaleIdentityEntry::default();
        entries.insert(ip, Arc::clone(&entry));
        entry
    }

    async fn get_or_resolve(
        &self,
        ip: std::net::IpAddr,
        resolve: impl Future<Output = Result<String>>,
    ) -> Result<String> {
        const POSITIVE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
        const NEGATIVE_TTL: std::time::Duration = std::time::Duration::from_secs(5);
        let entry = self.entry(ip);
        let mut cached_entry = entry.lock().await;
        if let Some((at, cached)) = cached_entry.as_ref() {
            let ttl = if cached.is_ok() {
                POSITIVE_TTL
            } else {
                NEGATIVE_TTL
            };
            if at.elapsed() < ttl {
                return cached.clone().map_err(|error| eyre!(error));
            }
        }
        let result = resolve.await.map_err(|error| error.to_string());
        *cached_entry = Some((std::time::Instant::now(), result.clone()));
        result.map_err(|error| eyre!(error))
    }
}

struct AttachmentSize {
    session: SessionId,
    client: String,
    rows: u16,
    cols: u16,
}

struct PaneReaperRegistration {
    child: Box<dyn Child + Send>,
    pane: PaneId,
    handle: Arc<PaneHandle>,
    state: Arc<ServerState>,
    keep_open: bool,
}

fn note_pane_exited(
    state: &Arc<ServerState>,
    handle: &Arc<PaneHandle>,
    pane: &PaneId,
    code: i32,
    keep_open: bool,
) {
    let program_records = {
        let mut core = handle.core.lock().unwrap();
        if matches!(core.status, PaneStatus::Running) {
            core.status = PaneStatus::Exited(code);
            handle.deactivate();
        }
        core.parser
            .callbacks_mut()
            .clear_transient_program_records();
        take_program_status_change(&mut core)
    };
    handle.mark_dirty();
    let session = handle.session_id();
    bump_session_revision(state, &session);
    let window = window_for_pane(state, &session, pane);
    let activity_records = program_records
        .as_ref()
        .map(|change| change.activity_records.clone())
        .unwrap_or_default();
    if let Some(change) = program_records {
        state.event_for(
            "program_status_changed",
            Some(&session),
            window.as_ref(),
            Some(pane),
            serde_json::json!({"records": change.records, "reports": change.reports}),
        );
    }
    update_pane_activity_with_records(state, handle, &activity_records);
    state.event_for(
        "pane_exited",
        Some(&handle.session_id()),
        window.as_ref(),
        Some(pane),
        serde_json::json!({"exit_status": code}),
    );
    state.note_persistent_mutation();
    if !keep_open {
        close_pane_by_id(state, pane, false);
    }
}

fn spawn_pane_reaper() -> std::sync::mpsc::Sender<PaneReaperRegistration> {
    let (sender, receiver) = std::sync::mpsc::channel::<PaneReaperRegistration>();
    std::thread::spawn(move || {
        let mut children = Vec::new();
        loop {
            match receiver.recv_timeout(Duration::from_millis(10)) {
                Ok(registration) => children.push(registration),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) if children.is_empty() => {
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {}
            }
            while let Ok(registration) = receiver.try_recv() {
                children.push(registration);
            }
            let mut index = 0;
            while index < children.len() {
                let status = children[index].child.try_wait();
                let exited = match status {
                    Ok(Some(status)) => Some(status.exit_code() as i32),
                    Ok(None) => None,
                    Err(_) => Some(1),
                };
                let Some(code) = exited else {
                    index += 1;
                    continue;
                };
                let registration = children.swap_remove(index);
                note_pane_exited(
                    &registration.state,
                    &registration.handle,
                    &registration.pane,
                    code,
                    registration.keep_open,
                );
            }
        }
    });
    sender
}

#[cfg(unix)]
struct PaneOutputRegistration {
    reader: std::fs::File,
    pane: PaneId,
    handle: Arc<PaneHandle>,
    state: Arc<ServerState>,
}

#[cfg(unix)]
struct PaneOutputHub {
    queues: Vec<std::sync::mpsc::Sender<PaneOutputRegistration>>,
    wakes: Vec<rustix::fd::OwnedFd>,
    pending: Vec<Arc<AtomicUsize>>,
    next_lane: AtomicUsize,
}

#[cfg(unix)]
impl PaneOutputHub {
    fn register(
        &self,
        registration: PaneOutputRegistration,
    ) -> Result<(), std::sync::mpsc::SendError<PaneOutputRegistration>> {
        let lane = self.next_lane.fetch_add(1, Ordering::Relaxed) % self.queues.len();
        self.queues[lane].send(registration)?;
        if self.pending[lane].swap(1, Ordering::SeqCst) == 0 {
            let _ = rustix::io::write(&self.wakes[lane], &[1]);
        }
        Ok(())
    }
}

#[cfg(unix)]
fn output_batch_flush_wait(batch: &OutputBatchState, now: Instant) -> (bool, Option<Duration>) {
    match batch.flush_at {
        Some(deadline) if deadline <= now => (true, None),
        Some(deadline) => (false, Some(deadline.saturating_duration_since(now))),
        None => (false, None),
    }
}

#[cfg(unix)]
fn flush_due_output_batches(registrations: &[PaneOutputRegistration]) -> Option<Duration> {
    let mut wait = None;
    for registration in registrations {
        if !registration
            .handle
            .output_batch_pending
            .load(Ordering::Acquire)
        {
            continue;
        }
        let mut output = registration.handle.output_lock.lock().unwrap();
        let (flush, remaining) = {
            let Some(batch) = output.batch.as_deref() else {
                registration
                    .handle
                    .output_batch_pending
                    .store(false, Ordering::Release);
                continue;
            };
            output_batch_flush_wait(batch, Instant::now())
        };
        if flush {
            registration.handle.flush_output_batch_locked(&mut output);
        }
        drop(output);
        if let Some(remaining) = remaining {
            wait = Some(wait.map_or(remaining, |wait: Duration| wait.min(remaining)));
        }
    }
    wait
}

#[cfg(unix)]
fn spawn_pane_output_lane(
    receiver: std::sync::mpsc::Receiver<PaneOutputRegistration>,
    wake_reader: rustix::fd::OwnedFd,
    pending: Arc<AtomicUsize>,
) {
    std::thread::spawn(move || {
        let mut registrations = Vec::new();
        let mut bytes = vec![0_u8; PTY_READ_BYTES];
        let mut wake_bytes = [0_u8; 128];
        loop {
            if registrations.is_empty() {
                match receiver.recv() {
                    Ok(registration) => registrations.push(registration),
                    Err(_) => break,
                }
            }
            pending.store(0, Ordering::SeqCst);
            while let Ok(registration) = receiver.try_recv() {
                registrations.push(registration);
            }
            let batch_wait = flush_due_output_batches(&registrations);
            let timeout =
                rustix::event::Timespec::try_from(batch_wait.unwrap_or(Duration::from_secs(3600)))
                    .unwrap_or(rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 10_000_000,
                    });
            let mut poll_fds = smallvec::SmallVec::<[_; 16]>::new();
            poll_fds.push(rustix::event::PollFd::new(
                &wake_reader,
                rustix::event::PollFlags::IN,
            ));
            poll_fds.extend(registrations.iter().map(|registration| {
                rustix::event::PollFd::new(&registration.reader, rustix::event::PollFlags::IN)
            }));
            if rustix::event::poll(&mut poll_fds, Some(&timeout)).is_err() {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let ready: smallvec::SmallVec<[usize; 16]> = poll_fds
                .iter()
                .enumerate()
                .filter_map(|(index, poll_fd)| {
                    let events = poll_fd.revents();
                    events
                        .intersects(
                            rustix::event::PollFlags::IN
                                | rustix::event::PollFlags::ERR
                                | rustix::event::PollFlags::HUP
                                | rustix::event::PollFlags::NVAL,
                        )
                        .then_some(index)
                })
                .collect();
            drop(poll_fds);
            for index in ready.into_iter().rev() {
                if index == 0 {
                    let _ = rustix::io::read(&wake_reader, &mut wake_bytes);
                    continue;
                }
                let registration_index = index - 1;
                let count = loop {
                    let registration = &registrations[registration_index];
                    match rustix::io::read(&registration.reader, &mut bytes) {
                        Err(rustix::io::Errno::INTR) => continue,
                        result => break result,
                    }
                };
                match count {
                    Ok(count) if count > 0 => {
                        let registration = &registrations[registration_index];
                        process_pane_output(
                            &registration.state,
                            &registration.handle,
                            &registration.pane,
                            &bytes[..count],
                        );
                    }
                    Ok(_) | Err(_) => {
                        let registration = registrations.remove(registration_index);
                        finish_pane_output(
                            &registration.state,
                            &registration.handle,
                            &registration.pane,
                        );
                    }
                }
            }
        }
    });
}

#[cfg(unix)]
fn spawn_pane_output_workers() -> PaneOutputHub {
    let lanes = std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(2)
        .clamp(2, 8);
    let mut queues = Vec::with_capacity(lanes);
    let mut wakes = Vec::with_capacity(lanes);
    let mut pending = Vec::with_capacity(lanes);
    for _ in 0..lanes {
        let (sender, receiver) = std::sync::mpsc::channel::<PaneOutputRegistration>();
        let (wake_reader, wake) = rustix::pipe::pipe().expect("create pane output wake pipe");
        let _ = rustix::io::fcntl_setfd(&wake_reader, rustix::io::FdFlags::CLOEXEC);
        let _ = rustix::io::fcntl_setfd(&wake, rustix::io::FdFlags::CLOEXEC);
        let lane_pending = Arc::new(AtomicUsize::new(0));
        spawn_pane_output_lane(receiver, wake_reader, Arc::clone(&lane_pending));
        queues.push(sender);
        wakes.push(wake);
        pending.push(lane_pending);
    }
    PaneOutputHub {
        queues,
        wakes,
        pending,
        next_lane: AtomicUsize::new(0),
    }
}

fn process_pane_output(
    state: &Arc<ServerState>,
    handle: &Arc<PaneHandle>,
    pane: &PaneId,
    bytes: &[u8],
) {
    let mut output = handle.output_lock.lock().unwrap();
    handle.queue_output_locked(bytes, &mut output);
    if !handle.output_pooled.load(Ordering::Acquire)
        && handle.output_batch_pending.load(Ordering::Acquire)
    {
        schedule_output_flush(state, handle);
    }
    let (replies, title, clipboard_copy, program_records, detect) = {
        let mut core = handle.core.lock().unwrap();
        core.parser.process(bytes);
        core.output_bytes += bytes.len() as u64;
        core.last_output_at = Instant::now();
        core.output_generation = core.output_generation.wrapping_add(1);
        core.idle_reported = false;
        let callbacks = core.parser.callbacks_mut();
        let mut replies = std::mem::take(&mut callbacks.reply_chunks);
        if !callbacks.replies.is_empty() {
            replies.push(bytes::Bytes::from(std::mem::take(&mut callbacks.replies)));
        }
        let title = callbacks.take_title();
        let resize = callbacks.resize.take();
        let clipboard_copy = callbacks.copied.take();
        let program_records = take_program_status_change(&mut core);
        if let Some(title_update) = &title {
            core.title = title_update.as_ref().map(|title_bytes| {
                String::from_utf8_lossy(title_bytes)
                    .into_owned()
                    .into_boxed_str()
            });
        }
        if let Some((rows, cols)) = resize {
            core.rows = rows;
            core.cols = cols;
            core.parser.screen_mut().set_size(rows, cols);
        }
        let reported = !core.parser.callbacks().program_records().is_empty();
        let now = core.last_output_at;
        let detect = match core.detect.on_output(now, title.is_some(), reported) {
            crate::detect::DetectDecision::Skip => None,
            crate::detect::DetectDecision::Defer(delay) => Some(delay),
            crate::detect::DetectDecision::Run => detect_pane_locked(state, handle, &mut core),
        };
        (replies, title, clipboard_copy, program_records, detect)
    };
    drop(output);
    state.agents.note_output();
    if let Some(delay) = detect {
        schedule_pane_detection(state, handle, delay);
    }
    for reply in replies {
        if handle.write_terminal_reply(reply).is_err() {
            tracingless_eprintln(format_args!(
                "dropped terminal reply for pane {pane}: input queue is full or closed\n"
            ));
        }
    }
    let activity_records = program_records
        .as_ref()
        .map(|change| change.activity_records.as_slice())
        .unwrap_or(&[]);
    update_pane_activity_with_records(state, handle, activity_records);
    handle.mark_dirty();
    if let Some(change) = program_records {
        let session_id = handle.session_id();
        let window = window_for_pane(state, &session_id, pane);
        state.event_for(
            "program_status_changed",
            Some(&session_id),
            window.as_ref(),
            Some(pane),
            serde_json::json!({"records": change.records, "reports": change.reports}),
        );
    }
    if let Some(title) = title {
        let session_id = handle.session_id();
        let window = window_for_pane(state, &session_id, pane);
        state.event_for(
            "pane_title_changed",
            Some(&session_id),
            window.as_ref(),
            Some(pane),
            serde_json::json!({"title": title.as_ref().map(|bytes| String::from_utf8_lossy(bytes).into_owned())}),
        );
    }
    if let Some((selection, byte_len)) = clipboard_copy {
        let session_id = handle.session_id();
        let window = window_for_pane(state, &session_id, pane);
        state.event_for(
            "clipboard_changed",
            Some(&session_id),
            window.as_ref(),
            Some(pane),
            serde_json::json!({"selection": selection, "byte_len": byte_len}),
        );
    }
}

fn finish_pane_output(state: &Arc<ServerState>, handle: &Arc<PaneHandle>, pane: &PaneId) {
    let program_records = {
        let mut core = handle.core.lock().unwrap();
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
        let session_id = handle.session_id();
        let window = window_for_pane(state, &session_id, pane);
        state.event_for(
            "program_status_changed",
            Some(&session_id),
            window.as_ref(),
            Some(pane),
            serde_json::json!({"records": change.records, "reports": change.reports}),
        );
    }
    update_pane_activity_with_records(state, handle, &activity_records);
    let mut output = handle.output_lock.lock().unwrap();
    handle.flush_output_batch_locked(&mut output);
    handle.publish_output_locked(&[], handle.output_offset.load(Ordering::SeqCst));
    drop(output);
}

struct ServerStateOptions {
    endpoint: String,
    token: String,
    scrollback: usize,
    started: chrono::DateTime<chrono::Utc>,
    node: NodeInfo,
    tailscale_auth: bool,
    resize_policy: ResizePolicy,
    idle_timeout: Duration,
}

pub struct ServerState {
    root: PathBuf,
    node: NodeInfo,
    inner: RwLock<Inner>,
    automations: Arc<RwLock<BTreeMap<String, crate::wire::AutomationInfo>>>,
    automation_inflight: Arc<AtomicUsize>,
    events: broadcast::Sender<(Arc<Event>, Frame)>,
    shutdown: Arc<Notify>,
    endpoint: String,
    token: String,
    tailscale_auth: bool,
    resize_policy: ResizePolicy,
    scrollback: usize,
    started: chrono::DateTime<chrono::Utc>,
    clipboard: SharedClipboard,
    persisted_revisions: Mutex<HashMap<SessionId, u64>>,
    session_info_revision_cache: Mutex<HashMap<SessionId, (u64, u64)>>,
    persist_lock: Mutex<()>,
    persist_notify: Notify,
    event_journal: Mutex<EventJournal>,
    idle_timeout: Duration,
    idle_schedule: IdleSchedule,
    output_flush_schedule: OutputFlushSchedule,
    snapshot_epoch: Arc<AtomicU64>,
    snapshot_frames: Mutex<HashMap<SessionId, (SnapshotCacheKey, bytes::Bytes)>>,
    completion_waiters: Mutex<CompletionWaiters>,
    next_completion_waiter: AtomicU64,
    attachments: Mutex<BTreeMap<u64, AttachmentSize>>,
    next_attachment: AtomicU64,
    pane_reaper: std::sync::mpsc::Sender<PaneReaperRegistration>,
    active_panes: Arc<AtomicUsize>,
    #[cfg(unix)]
    output_queue: PaneOutputHub,
    memory_cache: Arc<Mutex<Option<(std::time::Instant, u64)>>>,
    memory_refreshing: Arc<AtomicBool>,
    tailscale_identities: TailscaleIdentityCache,
    runtime: Option<tokio::runtime::Handle>,
    agents: crate::agents::AgentService,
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

struct OutputFlushEntry {
    deadline: Instant,
    sequence: u64,
    pane: Arc<PaneHandle>,
}

impl PartialEq for OutputFlushEntry {
    fn eq(&self, other: &Self) -> bool {
        self.sequence == other.sequence
    }
}
impl Eq for OutputFlushEntry {}
impl PartialOrd for OutputFlushEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for OutputFlushEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.sequence.cmp(&self.sequence))
    }
}

struct OutputFlushSchedule {
    entries: Mutex<BinaryHeap<OutputFlushEntry>>,
    next_sequence: AtomicU64,
    wake: Notify,
}

impl Default for OutputFlushSchedule {
    fn default() -> Self {
        Self {
            entries: Mutex::new(BinaryHeap::new()),
            next_sequence: AtomicU64::new(0),
            wake: Notify::new(),
        }
    }
}

impl OutputFlushSchedule {
    fn push(&self, deadline: Instant, pane: Arc<PaneHandle>) {
        let sequence = self.next_sequence.fetch_add(1, Ordering::Relaxed);
        self.entries.lock().unwrap().push(OutputFlushEntry {
            deadline,
            sequence,
            pane,
        });
        self.wake.notify_one();
    }

    fn pop_due(&self, now: Instant) -> Vec<OutputFlushEntry> {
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

fn schedule_output_flush(state: &Arc<ServerState>, pane: &Arc<PaneHandle>) {
    if pane
        .output_flush_scheduled
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        state
            .output_flush_schedule
            .push(Instant::now() + OUTPUT_BATCH_IDLE, Arc::clone(pane));
    }
}

fn spawn_output_flush_monitor(state: &Arc<ServerState>) {
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let shutdown = Arc::clone(&state.shutdown);
        loop {
            let now = Instant::now();
            let due = state.output_flush_schedule.pop_due(now);
            if due.is_empty() {
                let wait = state
                    .output_flush_schedule
                    .next_deadline()
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::from_secs(3_600));
                let shutdown_notification = shutdown.notified();
                tokio::pin!(shutdown_notification);
                if tokio::select! {
                    () = tokio::time::sleep(wait) => false,
                    () = state.output_flush_schedule.wake.notified() => false,
                    () = &mut shutdown_notification => true,
                } {
                    break;
                }
                continue;
            }

            for entry in due {
                let pane = entry.pane;
                let mut output = pane.output_lock.lock().unwrap();
                let mut reschedule = None;
                if let Some(batch) = output.batch.as_deref()
                    && !batch.pending.is_empty()
                {
                    let deadline = batch.flush_at;
                    if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
                        pane.output_flush_scheduled.store(false, Ordering::Release);
                        pane.flush_output_batch_locked(&mut output);
                    } else {
                        reschedule = deadline;
                    }
                } else {
                    pane.output_flush_scheduled.store(false, Ordering::Release);
                    pane.output_batch_pending.store(false, Ordering::Release);
                }
                drop(output);
                if let Some(deadline) = reschedule {
                    state.output_flush_schedule.push(deadline, pane);
                }
            }
        }
    });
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

fn record_automation_result(
    automations: &Arc<RwLock<BTreeMap<String, crate::wire::AutomationInfo>>>,
    automation_id: &str,
    result: std::io::Result<std::process::ExitStatus>,
) {
    if let Some(stored) = automations.write().unwrap().get_mut(automation_id) {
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
}

fn automations_file(root: &Path) -> PathBuf {
    root.join("automations.json")
}

fn load_automations(root: &Path) -> BTreeMap<String, crate::wire::AutomationInfo> {
    let Ok(bytes) = std::fs::read(automations_file(root)) else {
        return BTreeMap::new();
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
            BTreeMap::new()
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
    #[cfg(test)]
    fn new(root: PathBuf, options: ServerStateOptions) -> Self {
        Self::new_with_event_journal(root, options, EventJournalOptions::default())
    }

    fn new_with_event_journal(
        root: PathBuf,
        options: ServerStateOptions,
        event_journal_options: EventJournalOptions,
    ) -> Self {
        let (events, _) = broadcast::channel(1024);
        let automations = load_automations(&root);
        Self {
            root: root.clone(),
            node: options.node,
            inner: RwLock::new(Inner {
                sessions: HashMap::new(),
                session_target_index: SessionTargetIndex::default(),
                panes: HashMap::new(),
                pane_stream_index: HashMap::new(),
                pane_target_index: PaneTargetIndex::default(),
                tombstones: HashMap::new(),
                tombstone_target_index: TombstoneTargetIndex::default(),
                next_tombstone: 0,
            }),
            automations: Arc::new(RwLock::new(automations)),
            automation_inflight: Arc::new(AtomicUsize::new(0)),
            events,
            shutdown: Arc::new(Notify::new()),
            endpoint: options.endpoint,
            token: options.token,
            tailscale_auth: options.tailscale_auth,
            resize_policy: options.resize_policy,
            scrollback: options.scrollback,
            started: options.started,
            clipboard: Arc::new(RwLock::new(ClipboardStore::default())),
            persisted_revisions: Mutex::new(HashMap::new()),
            session_info_revision_cache: Mutex::new(HashMap::new()),
            persist_lock: Mutex::new(()),
            persist_notify: Notify::new(),
            event_journal: Mutex::new(EventJournal::open_with_options(
                &journal_file(&root),
                event_journal_options,
            )),
            idle_schedule: IdleSchedule::default(),
            output_flush_schedule: OutputFlushSchedule::default(),
            idle_timeout: options.idle_timeout,
            snapshot_epoch: Arc::new(AtomicU64::new(1)),
            snapshot_frames: Mutex::new(HashMap::new()),
            completion_waiters: Mutex::new(CompletionWaiters::default()),
            next_completion_waiter: AtomicU64::new(1),
            attachments: Mutex::new(BTreeMap::new()),
            next_attachment: AtomicU64::new(1),
            pane_reaper: spawn_pane_reaper(),
            active_panes: Arc::new(AtomicUsize::new(0)),
            #[cfg(unix)]
            output_queue: spawn_pane_output_workers(),
            memory_cache: Arc::new(Mutex::new(None)),
            memory_refreshing: Arc::new(AtomicBool::new(false)),
            tailscale_identities: TailscaleIdentityCache::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
            agents: crate::agents::AgentService::new(&root),
        }
    }

    fn note_persistent_mutation(&self) {
        self.persist_notify.notify_one();
    }

    fn persist_sessions(&self) -> Result<()> {
        let _guard = self.persist_lock.lock().unwrap();
        let mut errors = Vec::new();
        let changed: Vec<(SessionId, u64)> = {
            let inner = self.inner.read().unwrap();
            let persisted = self.persisted_revisions.lock().unwrap();
            inner
                .sessions
                .values()
                .filter(|session| persisted.get(&session.id) != Some(&session.revision))
                .map(|session| (session.id.clone(), session.revision))
                .collect()
        };
        for (id, revision) in changed {
            let encoded = {
                let inner = self.inner.read().unwrap();
                inner
                    .sessions
                    .get(&id)
                    .and_then(|session| encode_session_record(&inner, session))
            };
            let Some(encoded) = encoded else {
                continue;
            };
            match write_session_store_file(&self.root, &id, &encoded) {
                Ok(()) => {
                    self.persisted_revisions
                        .lock()
                        .unwrap()
                        .insert(id, revision);
                }
                Err(error) => errors.push(format!("{id}: {error}")),
            }
        }
        let stale_sessions: Vec<SessionId> = {
            let inner = self.inner.read().unwrap();
            let persisted = self.persisted_revisions.lock().unwrap();
            persisted
                .keys()
                .filter(|id| !inner.sessions.contains_key(*id))
                .cloned()
                .collect()
        };
        for id in stale_sessions {
            match std::fs::remove_file(session_store_path(&self.root, &id)) {
                Ok(()) => {
                    self.persisted_revisions.lock().unwrap().remove(&id);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.persisted_revisions.lock().unwrap().remove(&id);
                }
                Err(error) => errors.push(format!("{id}: could not delete stale backup: {error}")),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            bail!(
                "could not persist mux session backups: {}",
                errors.join("; ")
            )
        }
    }

    fn remove_snapshot_frame(&self, session: &SessionId) {
        self.snapshot_frames.lock().unwrap().remove(session);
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
        let event = {
            let mut journal = self.event_journal.lock().unwrap();
            let Ok((event, frame)) = journal.publish(event) else {
                return;
            };
            let event = Arc::new(event);
            let _ = self.events.send((Arc::clone(&event), frame));
            event
        };
        self.notify_completion_waiters(&event);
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

    fn register_completion_waiter(
        &self,
        kind: &str,
        target: &str,
    ) -> (u64, CompletionWaiterKey, oneshot::Receiver<Option<i32>>) {
        let kind = match kind {
            "pane" => CompletionKind::Pane,
            "window" => CompletionKind::Window,
            _ => CompletionKind::Session,
        };
        let key = CompletionWaiterKey {
            kind,
            target: target.to_owned(),
        };
        let id = self.next_completion_waiter.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.completion_waiters
            .lock()
            .unwrap()
            .entries_mut(kind)
            .entry(key.target.clone())
            .or_default()
            .push((id, sender));
        (id, key, receiver)
    }

    fn remove_completion_waiter(&self, key: &CompletionWaiterKey, waiter_id: u64) {
        let mut waiters = self.completion_waiters.lock().unwrap();
        let entries_by_target = waiters.entries_mut(key.kind);
        if let Some(entries) = entries_by_target.get_mut(&key.target) {
            entries.retain(|(id, _)| *id != waiter_id);
            if entries.is_empty() {
                entries_by_target.remove(&key.target);
            }
        }
    }

    fn notify_completion_waiters(&self, event: &Event) {
        let (kind, target) = match event.kind.as_str() {
            "pane_exited" | "pane_closed" => (
                CompletionKind::Pane,
                event.pane.as_ref().map(PaneId::as_str),
            ),
            "window_closed" => (
                CompletionKind::Window,
                event.window.as_ref().map(WindowId::as_str),
            ),
            "session_destroyed" => (
                CompletionKind::Session,
                event.session.as_ref().map(SessionId::as_str),
            ),
            _ => return,
        };
        let Some(target) = target else { return };
        let entries = self
            .completion_waiters
            .lock()
            .unwrap()
            .entries_mut(kind)
            .remove(target)
            .unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        let exit_status = event
            .data
            .get("exit_status")
            .and_then(serde_json::Value::as_i64)
            .map(|code| code as i32);
        for (_, sender) in entries {
            let _ = sender.send(exit_status);
        }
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
            if let Some(runtime) = &self.runtime {
                runtime.spawn(async move {
                    let _guard = guard;
                    let Some((program, args)) = automation.command.split_first() else {
                        return;
                    };
                    let mut command = tokio::process::Command::new(program);
                    command.args(args);
                    command.env("HL_MUX_EVENT_JSON", event_json.as_ref());
                    command.env("HL_MUX_EVENT_KIND", event_kind.as_ref());
                    command.env("HL_MUX_AUTOMATION_ID", &automation_id);
                    if let Some(session) = &event_session {
                        command.env("HL_MUX_SESSION", session.as_ref());
                    }
                    if let Some(window) = &event_window {
                        command.env("HL_MUX_WINDOW", window.as_ref());
                    }
                    if let Some(pane) = &event_pane {
                        command.env("HL_MUX_PANE", pane.as_ref());
                    }
                    let result = match command.spawn() {
                        Ok(mut child) => child.wait().await,
                        Err(error) => Err(error),
                    };
                    record_automation_result(&automations, &automation_id, result);
                });
                continue;
            }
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

    fn memory_bytes(&self) -> Option<u64> {
        const MEMORY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(1);
        let now = std::time::Instant::now();
        let cached = *self.memory_cache.lock().unwrap();
        if let Some((at, bytes)) = cached
            && now.duration_since(at) < MEMORY_CACHE_TTL
        {
            return Some(bytes);
        }
        if self
            .memory_refreshing
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            let cache = Arc::clone(&self.memory_cache);
            let refreshing = Arc::clone(&self.memory_refreshing);
            std::thread::spawn(move || {
                if let Some(bytes) = rss_bytes() {
                    *cache.lock().unwrap() = Some((std::time::Instant::now(), bytes));
                }
                refreshing.store(false, Ordering::Relaxed);
            });
        }
        cached.map(|(_, bytes)| bytes)
    }

    fn node_status(&self) -> wire::NodeStatus {
        let memory_bytes = self.memory_bytes();
        let inner = self.inner.read().unwrap();
        wire::NodeStatus {
            node: Some(std::sync::Arc::new(self.node.clone())),
            endpoint: self.endpoint.clone().into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            sessions: inner.sessions.len(),
            panes: inner.panes.len(),
            active_panes: Some(self.active_panes.load(Ordering::Relaxed)),
            memory_bytes,
        }
    }

    fn node_status_frame(&self, request_id: u64, compact: bool) -> Option<wire::Frame> {
        let memory_bytes = self.memory_bytes();
        let inner = self.inner.read().unwrap();
        let dynamic = wire::NodeStatusDynamic {
            sessions: inner.sessions.len(),
            panes: inner.panes.len(),
            active_panes: Some(self.active_panes.load(Ordering::Relaxed)),
            memory_bytes,
        };
        if compact {
            return wire::encode_node_status_compact_response(request_id, dynamic);
        }
        wire::encode_node_status_response_ref(
            request_id,
            wire::NodeStatusRef {
                node: Some(&self.node),
                endpoint: &self.endpoint,
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
                sessions: dynamic.sessions,
                panes: dynamic.panes,
                active_panes: dynamic.active_panes,
                memory_bytes,
            },
        )
    }

    fn status(&self) -> ServerStatus {
        let memory_bytes = self.memory_bytes();
        let inner = self.inner.read().unwrap();
        let journal = self.event_journal.lock().unwrap();
        let mut capabilities = vec![
            "pane_scrollback".into(),
            "conditional_capture".into(),
            "tail_capture".into(),
            "node_identity".into(),
            "session_restore".into(),
            "event_journal".into(),
            "event_sync".into(),
            wire::CAPABILITY_CONDITIONAL_SESSION_LISTS.into(),
            wire::CAPABILITY_NODE_STATUS.into(),
            wire::CAPABILITY_STATUS_BINARY.into(),
            wire::CAPABILITY_STREAM_ATTACH.into(),
            wire::CAPABILITY_STREAM_EXCLUSIVE.into(),
            wire::CAPABILITY_STREAM_METADATA.into(),
            "conditional_session_inspection".into(),
            "session_viewport".into(),
            "conditional_clipboard".into(),
            "conditional_automation_lists".into(),
            "conditional_pane_inspection".into(),
            "program_status".into(),
            "pane_status_fanin".into(),
            "resize_policies".into(),
            "pane_activity_events".into(),
            wire::CAPABILITY_AGENTS.into(),
            wire::CAPABILITY_AGENT_DETECTION.into(),
            wire::CAPABILITY_AGENTS_V2.into(),
            wire::CAPABILITY_SNAPSHOT_LZ4.into(),
            wire::CAPABILITY_SNAPSHOT_ZSTD.into(),
            wire::CAPABILITY_SNAPSHOT_DELTA.into(),
            wire::CAPABILITY_CAPTURE_ZSTD.into(),
            wire::CAPABILITY_EVENT_BATCH_ZSTD.into(),
        ];
        if self.tailscale_auth {
            capabilities.push(wire::CAPABILITY_TAILSCALE_AUTH.into());
        }
        ServerStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            capabilities,
            node: Some(self.node.clone()),
            pid: std::process::id(),
            endpoint: self.endpoint.clone(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            sessions: inner.sessions.len(),
            panes: inner.panes.len(),
            active_panes: Some(self.active_panes.load(Ordering::Relaxed)),
            memory_bytes,
            resize_policy: Some(self.resize_policy.as_str().into()),
            started: self.started,
            event_journal: Some(EventJournalStatus {
                oldest_sequence: journal.oldest_sequence(),
                latest_sequence: journal.latest_sequence(),
                retained_events: journal.retained_events(),
                retained_bytes: journal.retained_bytes(),
                capacity_events: journal.capacity_events(),
                capacity_bytes: journal.capacity_bytes(),
                durable: journal.durable(),
                published_events: journal.published_events(),
                evicted_events: journal.evicted_events(),
                sync_requests: journal.sync_requests(),
                sync_resets: journal.sync_resets(),
                compactions: journal.compactions(),
                durable_write_errors: journal.durable_write_errors(),
                journal_id: Some(journal.id().to_string()),
            }),
        }
    }
}

fn encode_session_record(inner: &Inner, session: &Session) -> Option<Vec<u8>> {
    let mut seen = std::collections::HashSet::new();
    let mut panes = Vec::new();
    for window in &session.windows {
        for pane_id in window.layout.pane_ids() {
            if !seen.insert(pane_id.clone()) {
                continue;
            }
            let Some(pane) = inner.panes.get(&pane_id).map(std::convert::AsRef::as_ref) else {
                continue;
            };
            let running = {
                let core = pane.core.lock().unwrap();
                matches!(core.status, PaneStatus::Running)
            };
            panes.push(StoredPaneRef {
                id: &pane.id,
                label: pane.label.lock().unwrap().clone(),
                cwd: &pane.cwd,
                command: &pane.command,
                keep_open: pane.keep_open,
                resume: pane.resume,
                scrollback: pane.scrollback,
                input_locked: pane.input_locked.load(Ordering::Relaxed),
                running,
            });
        }
    }
    let windows = session
        .windows
        .iter()
        .map(|window| StoredWindowRef {
            id: &window.id,
            label: &window.label,
            layout: &window.layout,
            focused: &window.focused,
            previous_focused: &window.previous_focused,
            zoomed: &window.zoomed,
        })
        .collect();
    let active_window = &session.windows.get(session.active_window)?.id;
    let record = StoredSessionRef {
        magic: SESSION_STORE_MAGIC,
        version: SESSION_STORE_VERSION,
        id: &session.id,
        label: &session.label,
        active_window,
        revision: session.revision,
        rows: session.rows,
        cols: session.cols,
        windows,
        panes,
    };
    let mut bytes = bincode::serialize(&record).ok()?;
    if session.fixed_viewport {
        bytes.push(1);
    }
    Some(bytes)
}

fn write_session_store_file(root: &Path, id: &SessionId, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let directory = session_store_dir(root);
    std::fs::create_dir_all(&directory)?;
    let path = session_store_path(root, id);
    let tmp = path.with_extension("tmp");
    if tmp.exists() {
        std::fs::remove_file(&tmp)?;
    }
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        drop(file);
        std::fs::rename(&tmp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn spawn_session_store_worker(state: Arc<ServerState>) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                () = state.shutdown.notified() => break,
                () = state.persist_notify.notified() => {
                    if let Err(error) = state.persist_sessions() {
                        tracingless_eprintln(format_args!("could not persist mux sessions: {error}\n"));
                    }
                }
            }
        }
    });
}

fn retain_newest_duplicate_pane_owners(files: &mut [StoredSessionFile]) {
    let mut owners: HashMap<PaneId, (SessionId, std::time::SystemTime)> = HashMap::new();
    for file in files.iter() {
        for pane in &file.record.panes {
            owners
                .entry(pane.id.clone())
                .and_modify(|(owner, modified)| {
                    if file.modified > *modified {
                        *owner = file.record.id.clone();
                        *modified = file.modified;
                    }
                })
                .or_insert_with(|| (file.record.id.clone(), file.modified));
        }
    }
    for file in files.iter_mut() {
        let session_id = file.record.id.clone();
        file.record.panes.retain(|pane| {
            owners
                .get(&pane.id)
                .is_some_and(|(owner, _)| owner == &session_id)
        });
    }
}

fn restore_sessions(state: &Arc<ServerState>) {
    let mut files = load_session_records(&state.root);
    retain_newest_duplicate_pane_owners(&mut files);
    for file in files {
        let id = file.record.id.clone();
        if let Err(error) = restore_session_record(state, file.record, file.fixed_viewport) {
            tracingless_eprintln(format_args!(
                "could not restore mux session {id}: {error}\n"
            ));
        }
    }
}

fn restore_session_record(
    state: &Arc<ServerState>,
    record: StoredSession,
    fixed_viewport: bool,
) -> Result<()> {
    if record.windows.is_empty() {
        bail!("stored session has no windows");
    }
    let session_id = record.id;
    if state
        .inner
        .read()
        .unwrap()
        .sessions
        .contains_key(&session_id)
    {
        bail!("session is already running");
    }
    let mut pane_specs: HashMap<PaneId, StoredPane> = HashMap::new();
    for pane in record.panes {
        if pane_specs.insert(pane.id.clone(), pane).is_some() {
            bail!("stored session has a duplicate pane id");
        }
    }
    if pane_specs
        .keys()
        .any(|pane| state.inner.read().unwrap().panes.contains_key(pane))
    {
        bail!("stored session pane id is already running");
    }
    let mut windows = Vec::new();
    let mut handles = Vec::new();
    for stored_window in record.windows {
        let mut layout = stored_window.layout;
        let mut missing = Vec::new();
        let mut window_handles = Vec::new();
        for pane_id in layout.pane_ids() {
            let Some(stored_pane) = pane_specs.remove(&pane_id) else {
                missing.push(pane_id);
                continue;
            };
            if !stored_pane.running || (!stored_pane.resume && !stored_pane.command.argv.is_empty())
            {
                missing.push(pane_id);
                continue;
            }
            let spawn = stored_pane.spawn_request();
            match spawn_process_with_id(
                state,
                &session_id,
                &spawn,
                DEFAULT_ROWS,
                DEFAULT_COLS,
                pane_id.clone(),
                None,
            ) {
                Ok(handle) => {
                    handle
                        .input_locked
                        .store(stored_pane.input_locked, Ordering::Relaxed);
                    window_handles.push(handle);
                }
                Err(error) => {
                    tracingless_eprintln(format_args!(
                        "could not restore mux pane {pane_id}: {error}\n"
                    ));
                    missing.push(pane_id);
                }
            }
        }
        let mut empty = false;
        for pane_id in missing {
            if matches!(&layout, Layout::Pane(id) if id == &pane_id) {
                empty = true;
                break;
            }
            layout.remove(&pane_id);
        }
        if empty {
            for handle in window_handles {
                handle.close();
            }
            continue;
        }
        let Some(first_pane) = layout.first_pane() else {
            for handle in window_handles {
                handle.close();
            }
            continue;
        };
        let focused = if layout.contains(&stored_window.focused) {
            stored_window.focused
        } else {
            first_pane
        };
        let previous_focused = stored_window
            .previous_focused
            .filter(|pane| layout.contains(pane));
        let zoomed = stored_window.zoomed.filter(|pane| layout.contains(pane));
        windows.push(Window {
            id: stored_window.id,
            label: stored_window.label,
            layout,
            focused,
            previous_focused,
            zoomed,
        });
        handles.extend(window_handles);
    }
    if windows.is_empty() {
        for handle in handles {
            handle.close();
        }
        bail!("stored session has no restorable panes");
    }
    let active_window = windows
        .iter()
        .position(|window| window.id == record.active_window)
        .unwrap_or(windows.len() - 1);
    let window_ids: Vec<WindowId> = windows.iter().map(|window| window.id.clone()).collect();
    let mut session = Session {
        id: session_id.clone(),
        label: record.label,
        windows,
        window_target_index: WindowTargetIndex::default(),
        pane_window_index: hashbrown::HashMap::default(),
        active_window,
        revision: record.revision,
        rows: record.rows.max(1),
        cols: record.cols.max(1),
        fixed_viewport,
        viewport_update: Arc::default(),
    };
    session.rebuild_window_target_index();
    {
        let mut inner = state.inner.write().unwrap();
        for handle in handles {
            inner.index_pane(&handle);
            handle.activate();
            inner.panes.insert(handle.id.clone(), handle);
        }
        inner.index_session(&session);
        inner.sessions.insert(session_id.clone(), session);
    }
    for window_id in window_ids {
        resize_window_panes(state, &session_id, &window_id);
    }
    state
        .persisted_revisions
        .lock()
        .unwrap()
        .insert(session_id.clone(), record.revision);
    state.event_for(
        "session_restored",
        Some(&session_id),
        None,
        None,
        serde_json::Value::Null,
    );
    Ok(())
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
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/bin/ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let kb = String::from_utf8(output.stdout)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?;
        kb.checked_mul(1024)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

#[derive(Clone, Copy, Default)]
struct ClientCapabilities {
    output_lz4: bool,
    output_zstd: bool,
    output_v2: bool,
    output_v3: bool,
    snapshot_lz4: bool,
    snapshot_zstd: bool,
    snapshot_delta: bool,
    capture_zstd: bool,
    capture_binary: bool,
    event_batch_zstd: bool,
    stream_binary: bool,
    stream_metadata: bool,
    status_binary: bool,
}

impl ClientCapabilities {
    fn new(capabilities: &[String]) -> Self {
        Self {
            output_lz4: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_OUTPUT_LZ4),
            output_zstd: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_OUTPUT_ZSTD),
            output_v2: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_OUTPUT_V2),
            output_v3: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_OUTPUT_V3),
            snapshot_lz4: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_SNAPSHOT_LZ4),
            snapshot_zstd: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_SNAPSHOT_ZSTD),
            snapshot_delta: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_SNAPSHOT_DELTA),
            capture_zstd: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_CAPTURE_ZSTD),
            capture_binary: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_CAPTURE_BINARY),
            event_batch_zstd: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_EVENT_BATCH_ZSTD),
            stream_binary: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_STREAM_BINARY),
            stream_metadata: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_STREAM_METADATA),
            status_binary: capabilities
                .iter()
                .any(|capability| capability == wire::CAPABILITY_STATUS_BINARY),
        }
    }
}

fn tailscale_mesh_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => tailscale_mesh_ipv4(ip),
        std::net::IpAddr::V6(ip) => {
            ip.to_ipv4_mapped()
                .as_ref()
                .is_some_and(tailscale_mesh_ipv4)
                || ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0]
        }
    }
}

fn tailscale_mesh_ipv4(ip: &std::net::Ipv4Addr) -> bool {
    ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 64
}

fn parse_tailscale_whois(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    value
        .get("UserProfile")
        .and_then(|profile| profile.get("LoginName"))
        .and_then(|login| login.as_str())
        .map(str::trim)
        .filter(|identity| !identity.is_empty())
        .map(str::to_owned)
}

fn parse_tailscale_owner(bytes: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let user_id = value.get("Self")?.get("UserID")?.as_u64()?;
    value
        .get("User")?
        .get(user_id.to_string())?
        .get("LoginName")?
        .as_str()
        .map(str::trim)
        .filter(|login| !login.is_empty())
        .map(str::to_owned)
}

fn tailscale_admits(owner: &str, login: &str) -> bool {
    owner.eq_ignore_ascii_case(login)
}

async fn tailscale_owner() -> Result<&'static str> {
    static OWNER: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();
    let owner = OWNER
        .get_or_try_init(|| async {
            let query = tokio::process::Command::new(tailscale_binary())
                .args(["status", "--json"])
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .output();
            let output = tokio::time::timeout(std::time::Duration::from_millis(3000), query)
                .await
                .map_err(|_| eyre!("tailscale status timed out"))??;
            if !output.status.success() {
                bail!("tailscale status failed");
            }
            parse_tailscale_owner(&output.stdout)
                .ok_or_else(|| eyre!("tailscale status did not identify the daemon owner"))
        })
        .await?;
    Ok(owner.as_str())
}

fn tailscale_binary() -> PathBuf {
    for candidate in [
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ] {
        let path = PathBuf::from(candidate);
        if path.exists() {
            return path;
        }
    }
    "tailscale".into()
}

async fn tailscale_whois(ip: std::net::IpAddr) -> Result<String> {
    static WHOIS_PERMITS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let _permit = WHOIS_PERMITS
        .acquire()
        .await
        .map_err(|_| eyre!("tailscale whois concurrency limiter closed"))?;
    let query = tokio::process::Command::new(tailscale_binary())
        .args(["whois", "--json", &ip.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output();
    let output = tokio::time::timeout(std::time::Duration::from_millis(1500), query)
        .await
        .map_err(|_| eyre!("tailscale whois timed out"))??;
    if !output.status.success() {
        bail!(
            "tailscale whois failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_tailscale_whois(&output.stdout)
        .ok_or_else(|| eyre!("tailscale whois did not identify {ip}"))
}

async fn tailscale_identity(state: &ServerState, ip: std::net::IpAddr) -> Result<String> {
    state
        .tailscale_identities
        .get_or_resolve(ip, tailscale_whois(ip))
        .await
}

async fn handle_connection<T>(
    stream: T,
    state: Arc<ServerState>,
    tailscale_auth: bool,
    peer_addr: Option<SocketAddr>,
) -> Result<()>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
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
    let mut auth_method = "token";
    let mut tailscale_identity_value = None::<String>;
    if hello.token != state.token {
        let tailscale_peer = peer_addr
            .map(|address| address.ip())
            .is_some_and(|ip| tailscale_auth && tailscale_mesh_ip(&ip));
        if !tailscale_peer {
            bail!("bad mux server token");
        }
        let ip = peer_addr.expect("tailscale peer address").ip();
        let identity = tailscale_identity(&state, ip).await?;
        if !tailscale_admits(tailscale_owner().await?, &identity) {
            bail!("tailscale peer {identity} is not the daemon owner");
        }
        tailscale_identity_value = Some(identity);
        auth_method = "tailscale";
    }
    if hello.protocol != crate::model::PROTOCOL_VERSION {
        bail!("unsupported mux protocol {}", hello.protocol);
    }
    let capabilities = ClientCapabilities::new(&hello.capabilities);
    let client_id = uuid::Uuid::new_v4().to_string();
    state.event_for(
        "client_connected",
        None,
        None,
        None,
        serde_json::json!({
            "client": client_id,
            "auth": auth_method,
            "tailscale_identity": tailscale_identity_value,
        }),
    );
    let mut server_capabilities = vec![
        wire::CAPABILITY_SNAPSHOT_LZ4.into(),
        wire::CAPABILITY_SNAPSHOT_ZSTD.into(),
        wire::CAPABILITY_SNAPSHOT_DELTA.into(),
        wire::CAPABILITY_CAPTURE_ZSTD.into(),
        wire::CAPABILITY_CAPTURE_BINARY.into(),
        wire::CAPABILITY_OUTPUT_LZ4.into(),
        wire::CAPABILITY_OUTPUT_ZSTD.into(),
        wire::CAPABILITY_OUTPUT_V2.into(),
        wire::CAPABILITY_OUTPUT_V3.into(),
        wire::CAPABILITY_INPUT_V2.into(),
        wire::CAPABILITY_INPUT_LZ4.into(),
        wire::CAPABILITY_EVENT_BATCH_ZSTD.into(),
        wire::CAPABILITY_STREAM_RESUME.into(),
        wire::CAPABILITY_STREAM_BINARY.into(),
        wire::CAPABILITY_STREAM_METADATA.into(),
        wire::CAPABILITY_CONDITIONAL_SESSION_LISTS.into(),
        wire::CAPABILITY_NODE_STATUS.into(),
        wire::CAPABILITY_STATUS_BINARY.into(),
        wire::CAPABILITY_STATUS_COMPACT.into(),
        wire::CAPABILITY_STREAM_ATTACH.into(),
        wire::CAPABILITY_STREAM_EXCLUSIVE.into(),
    ];
    if tailscale_auth {
        server_capabilities.push(wire::CAPABILITY_TAILSCALE_AUTH.into());
    }
    let ok = Frame::json(
        wire::FRAME_HELLO_OK,
        &wire::HelloOk {
            protocol: crate::model::PROTOCOL_VERSION,
            server: env!("CARGO_PKG_VERSION").into(),
            capabilities: server_capabilities,
        },
    )?;
    wire::write_frame(&mut writer, &ok).await?;

    // Keep small control responses ahead of bulk terminal output on slow links.
    let (control_outgoing, mut control_rx) = mpsc::channel::<Frame>(32);
    let (bulk_outgoing, mut bulk_rx) = mpsc::channel::<Frame>(16);
    let writer_task = tokio::spawn(async move {
        const FRAME_WRITE_BATCH: usize = 64;
        let mut writer = tokio::io::BufWriter::with_capacity(16 * 1024, writer);
        let mut batch = Vec::with_capacity(FRAME_WRITE_BATCH);
        loop {
            let frame = tokio::select! {
                biased;
                frame = control_rx.recv() => frame,
                frame = bulk_rx.recv() => frame,
            };
            let Some(frame) = frame else {
                break;
            };
            batch.clear();
            batch.push(frame);
            while batch.len() < FRAME_WRITE_BATCH {
                match control_rx.try_recv().or_else(|_| bulk_rx.try_recv()) {
                    Ok(frame) => batch.push(frame),
                    Err(_) => break,
                }
            }
            if wire::write_frames(&mut writer, &batch).await.is_err() {
                break;
            }
        }
    });

    while let Some(frame) = wire::read_frame(&mut reader).await? {
        match frame.kind {
            wire::FRAME_NODE_STATUS_REQUEST => {
                if let Some((request_id, compact)) =
                    wire::decode_node_status_request(&frame.payload)
                {
                    if let Some(frame) = state.node_status_frame(request_id, compact) {
                        let _ = control_outgoing.send(frame).await;
                        continue;
                    }
                    let result = handle_request(
                        Arc::clone(&state),
                        Request::NodeStatus,
                        bulk_outgoing.clone(),
                        client_id.clone(),
                        capabilities,
                    )
                    .await;
                    send_response_frame(control_outgoing.clone(), capabilities, request_id, result)
                        .await;
                }
            }
            wire::FRAME_REQUEST => {
                let envelope: RequestEnvelope = frame.parse_json()?;
                if matches!(
                    envelope.op,
                    Request::Ping | Request::NodeStatus | Request::StreamPane { .. }
                ) {
                    let result = handle_request(
                        Arc::clone(&state),
                        envelope.op,
                        bulk_outgoing.clone(),
                        client_id.clone(),
                        capabilities,
                    )
                    .await;
                    send_response_frame(
                        control_outgoing.clone(),
                        capabilities,
                        envelope.request_id,
                        result,
                    )
                    .await;
                    continue;
                }
                let state = Arc::clone(&state);
                let bulk_outgoing = bulk_outgoing.clone();
                let control_outgoing = control_outgoing.clone();
                let client_id = client_id.clone();
                tokio::spawn(async move {
                    let result = handle_request(
                        state,
                        envelope.op,
                        bulk_outgoing,
                        client_id.clone(),
                        capabilities,
                    )
                    .await;
                    send_response_frame(
                        control_outgoing,
                        capabilities,
                        envelope.request_id,
                        result,
                    )
                    .await;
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
            wire::FRAME_INPUT_V2 | wire::FRAME_INPUT_V2_LZ4 => {
                let decoded =
                    wire::decode_input_v2(&frame.payload).and_then(|(stream, sequence, bytes)| {
                        if frame.kind == wire::FRAME_INPUT_V2 {
                            return Some((stream, sequence, bytes));
                        }
                        let uncompressed = bytes.get(..4).map(|prefix| {
                            u32::from_le_bytes(prefix.try_into().unwrap()) as usize
                        })?;
                        if uncompressed > 1024 * 1024 {
                            return None;
                        }
                        lz4_flex::block::decompress_size_prepended(&bytes)
                            .ok()
                            .map(bytes::Bytes::from)
                            .filter(|decoded| decoded.len() == uncompressed)
                            .map(|decoded| (stream, sequence, decoded))
                    });
                if let Some((_, sequence, _)) = wire::decode_input_v2(&frame.payload) {
                    let delivered = decoded.is_some_and(|(stream, _, bytes)| {
                        let handle = {
                            let inner = state.inner.read().unwrap();
                            inner
                                .pane_stream_index
                                .get(&stream)
                                .and_then(|pane| inner.panes.get(pane))
                                .cloned()
                        };
                        handle.is_some_and(|handle| handle.write_input(bytes).is_ok())
                    });
                    let reply = Frame {
                        kind: if delivered {
                            wire::FRAME_INPUT_ACK
                        } else {
                            wire::FRAME_INPUT_NACK
                        },
                        payload: wire::encode_input_ack(sequence),
                    };
                    let _ = control_outgoing.send(reply).await;
                }
            }
            wire::FRAME_DETACH => break,
            _ => {}
        }
    }
    drop(control_outgoing);
    drop(bulk_outgoing);
    writer_task.abort();
    let _ = writer_task.await;
    remove_client_output_subscriptions(&state, &client_id);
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

fn request_updates_session_store(op: &Request) -> bool {
    matches!(
        op,
        Request::NewSession { .. }
            | Request::KillSessions { .. }
            | Request::CreatePane { .. }
            | Request::ClosePanes { .. }
            | Request::MovePane { .. }
            | Request::CloseWindow { .. }
            | Request::SetWindowLayout { .. }
            | Request::MoveWindow { .. }
            | Request::SetPaneInputLock { .. }
            | Request::SwapPanes { .. }
            | Request::ResizePane { .. }
            | Request::ResizeSplit { .. }
            | Request::Focus { .. }
            | Request::Zoom { .. }
            | Request::ApplyLayout { .. }
            | Request::SetSessionViewport { .. }
            | Request::Rename { .. }
    )
}

async fn send_response_frame(
    outgoing: mpsc::Sender<Frame>,
    capabilities: ClientCapabilities,
    request_id: u64,
    result: Result<Response>,
) {
    let mut response = match result {
        Ok(response) => ResponseEnvelope::ok(request_id, response),
        Err(error) => ResponseEnvelope::error(request_id, error.to_string()),
    };
    if capabilities.status_binary
        && let Some(Response::NodeStatus(status)) = response.response.as_ref()
        && let Some(frame) = wire::encode_node_status_response(request_id, status)
    {
        let _ = outgoing.send(frame).await;
        return;
    }
    if capabilities.stream_binary
        && let Some(Response::Capture(capture)) = response.response.as_ref()
        && capture.output_offset.is_some()
        && capture.available_from.is_some()
        && let Some(frame) = wire::encode_stream_response_with_metadata(
            request_id,
            capture,
            capabilities.stream_metadata,
        )
    {
        let _ = outgoing.send(frame).await;
        return;
    }
    let binary_capture = capabilities
        .capture_binary
        .then(|| response.response.as_mut().and_then(extract_binary_capture));
    if let Some(Some(bytes)) = binary_capture {
        let frame = Frame {
            kind: wire::FRAME_CAPTURE_BINARY,
            payload: wire::encode_capture_binary(request_id, &bytes),
        };
        let _ = outgoing.send(frame).await;
    }
    if !capabilities.stream_metadata
        && let Some(Response::Capture(capture)) = response.response.as_mut()
    {
        capture.scrollback_generation = None;
    }
    if let Ok(frame) = Frame::json(wire::FRAME_RESPONSE, &response) {
        let _ = outgoing.send(frame).await;
    }
}

fn remove_client_output_subscriptions(state: &Arc<ServerState>, client_id: &str) {
    let panes: Vec<Arc<PaneHandle>> = {
        let inner = state.inner.read().unwrap();
        inner.panes.values().cloned().collect()
    };
    for pane in panes {
        pane.remove_output_client(client_id);
        if state.resize_policy == ResizePolicy::Smallest
            && let Some((rows, cols)) = pane.smallest_subscribed_size()
        {
            let _ = pane.resize(rows, cols);
        }
    }
}

const BINARY_CAPTURE_MIN_BYTES: usize = 1024;

fn extract_binary_capture(response: &mut Response) -> Option<Bytes> {
    let Response::Capture(capture) = response else {
        return None;
    };
    if capture.binary {
        return None;
    }
    let len = capture.binary_bytes.as_ref().map(|bytes| bytes.len())?;
    if len < BINARY_CAPTURE_MIN_BYTES || len + 8 > wire::MAX_FRAME {
        return None;
    }
    capture.binary = true;
    capture.binary_bytes.take()
}

async fn handle_request(
    state: Arc<ServerState>,
    op: Request,
    outgoing: mpsc::Sender<Frame>,
    client_id: String,
    capabilities: ClientCapabilities,
) -> Result<Response> {
    let updates_session_store = request_updates_session_store(&op);
    let response =
        handle_request_inner(Arc::clone(&state), op, outgoing, client_id, capabilities).await;
    if updates_session_store && response.is_ok() {
        state.note_persistent_mutation();
    }
    response
}

async fn handle_request_inner(
    state: Arc<ServerState>,
    op: Request,
    outgoing: mpsc::Sender<Frame>,
    client_id: String,
    capabilities: ClientCapabilities,
) -> Result<Response> {
    let output_subscriber = |rows: Option<u16>, cols: Option<u16>| OutputSubscriber {
        id: client_id.clone(),
        sender: outgoing.clone(),
        lz4: capabilities.output_lz4,
        zstd: capabilities.output_zstd,
        v2: capabilities.output_v2,
        v3: capabilities.output_v3,
        rows,
        cols,
    };
    match op {
        Request::Ping => Ok(Response::Pong),
        Request::ServerStatus => Ok(Response::ServerStatus(state.status())),
        Request::NodeStatus => Ok(Response::NodeStatus(state.node_status())),
        Request::GetSessionViewport { session } => {
            if session.trim().is_empty() {
                bail!("name a mux session");
            }
            let id = resolve_session(&state, Some(&session))?;
            session_viewport(&state, &id).map(Response::SessionViewport)
        }
        Request::SetSessionViewport { session, mode } => {
            if session.trim().is_empty() {
                bail!("name a mux session");
            }
            let id = resolve_session(&state, Some(&session))?;
            set_session_viewport(&state, &id, mode).map(Response::SessionViewport)
        }
        Request::ServerStop => {
            state.persist_sessions()?;
            let shutdown = &state.shutdown;
            shutdown.notify_waiters();
            Ok(Response::ServerStopped)
        }
        Request::NewSession {
            label,
            window_label,
            spawn,
        } => {
            let stream_output = spawn
                .stream_output
                .then(|| output_subscriber(spawn.rows, spawn.cols));
            new_session(&state, label, window_label, spawn, stream_output)
                .map(Response::CreatedSession)
        }
        Request::ListSessions => Ok(Response::Sessions(list_sessions(&state))),
        Request::ListSessionsConditional { since_revision } => Ok(Response::SessionList(
            list_sessions_conditional(&state, since_revision),
        )),
        Request::InspectSession {
            target,
            since_revision,
        } => {
            if let Some(since_revision) = since_revision {
                inspect_session_conditional(&state, &target, since_revision)
                    .map(Response::SessionInspection)
            } else {
                inspect_session(&state, &target).map(Response::Session)
            }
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
        } => {
            let stream_output = spawn
                .stream_output
                .then(|| output_subscriber(spawn.rows, spawn.cols));
            create_pane(
                &state,
                session,
                window,
                anchor,
                direction,
                ratio,
                new_window,
                focus,
                spawn,
                stream_output,
            )
            .map(Response::CreatedPane)
        }
        Request::ListWindows {
            session,
            since_revision,
        } => {
            if let Some(since_revision) = since_revision {
                list_windows_conditional(&state, session, since_revision).map(Response::WindowList)
            } else {
                list_windows(&state, session).map(Response::Windows)
            }
        }
        Request::ListPanes {
            session,
            since_revision,
        } => {
            if let Some(since_revision) = since_revision {
                list_panes_conditional(&state, session, since_revision).map(Response::PaneList)
            } else {
                list_panes(&state, session).map(Response::Panes)
            }
        }
        Request::InspectPane {
            target,
            session,
            since_revision,
        } => {
            if let Some(since_revision) = since_revision {
                inspect_pane_conditional(&state, &target, session, since_revision)
                    .map(Response::PaneInspection)
            } else {
                inspect_pane(&state, &target, session).map(Response::Pane)
            }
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
            pane.mark_dirty();
            bump_session_revision(&state, &pane.session_id());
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
            since_revision,
            lines,
        } => capture(
            &state,
            pane,
            session,
            window,
            CaptureOptions {
                format,
                trim,
                unwrap,
                since_revision,
                lines,
                zstd: capabilities.capture_zstd,
            },
        )
        .map(Response::Capture),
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
            pane.resize_for_client(state.resize_policy, &client_id, rows, cols)?;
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
            focus(&state, session.clone(), &target)?;
            mark_focused_pane_seen(&state, session.as_deref());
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
            let (accepted, attachment_id) = attach(&state, &session, rows, cols, &client_id)?;
            tokio::spawn(render_attached(
                Arc::clone(&state),
                accepted.session.clone(),
                attachment_id,
                outgoing,
                capabilities.snapshot_lz4,
                capabilities.snapshot_zstd,
                capabilities.snapshot_delta,
            ));
            Ok(Response::Attach(accepted))
        }
        Request::AttachResize {
            session,
            rows,
            cols,
        } => {
            resize_attachment(&state, &session, &client_id, rows, cols)?;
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
            pane,
            window,
            all,
            kinds,
            since_seq,
        } => {
            subscribe_events(
                state,
                EventSubscriptionSpec {
                    session,
                    pane,
                    window,
                    all,
                    kinds,
                    since_seq,
                    event_batch_zstd: capabilities.event_batch_zstd,
                },
                outgoing,
            )?;
            Ok(Response::EventsSubscribed)
        }
        Request::StreamPane {
            pane,
            session,
            rows,
            cols,
            compressed,
            since_output_offset,
            after,
            require_unwatched,
        } => stream_pane(
            &state,
            &pane,
            session.as_deref(),
            output_subscriber(rows, cols),
            compressed,
            capabilities.capture_zstd,
            since_output_offset,
            after,
            require_unwatched,
        )
        .map(Response::Capture),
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
        Request::AutomationList => Ok(Response::Automations(list_automations(&state))),
        Request::AutomationListConditional { since_revision } => Ok(Response::AutomationList(
            list_automations_conditional(&state, since_revision),
        )),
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
        Request::GetClipboard {
            selection,
            since_revision,
        } => {
            if let Some(since_revision) = since_revision {
                get_clipboard_conditional(&state, selection.as_deref(), since_revision)
            } else {
                get_clipboard(&state, selection.as_deref())
            }
        }
        Request::Agent(request) => crate::agents::handle(state, request)
            .await
            .map(Response::Agent),
        Request::ClearClipboard => {
            let mut clipboard = state.clipboard.write().unwrap();
            let existed = clipboard.data.take().is_some();
            if existed {
                clipboard.revision = clipboard_revision(None);
                drop(clipboard);
                state.event_for("clipboard_cleared", None, None, None, serde_json::json!({}));
            }
            Ok(Response::Done)
        }
    }
}

impl crate::agents::AgentHost for ServerState {
    fn agents(&self) -> &crate::agents::AgentService {
        &self.agents
    }

    fn pane_info(&self, pane: &PaneId) -> Option<PaneInfo> {
        let inner = self.inner.read().unwrap();
        let handle = inner.panes.get(pane)?;
        let session = handle.session_id();
        let window = inner.sessions.get(&session).and_then(|session| {
            session
                .pane_window_index
                .get(pane)
                .map(|index| session.windows[*index].id.clone())
        });
        Some(handle.info_with_session(self.idle_timeout, session, window))
    }

    fn pane_infos(&self) -> Vec<PaneInfo> {
        let inner = self.inner.read().unwrap();
        inner
            .panes
            .values()
            .map(|handle| {
                let session = handle.session_id();
                let window = inner.sessions.get(&session).and_then(|session| {
                    session
                        .pane_window_index
                        .get(&handle.id)
                        .map(|index| session.windows[*index].id.clone())
                });
                handle.info_with_session(self.idle_timeout, session, window)
            })
            .collect()
    }

    fn find_pane(self: &Arc<Self>, target: &str) -> Result<PaneInfo> {
        inspect_pane(self, target, None)
    }

    fn write_input(&self, pane: &PaneId, bytes: Bytes) -> Result<()> {
        let handle = self.inner.read().unwrap().panes.get(pane).cloned();
        handle
            .ok_or_else(|| eyre!("pane {pane} is closed"))?
            .write_input(bytes)
    }

    fn bracketed_paste(&self, pane: &PaneId) -> bool {
        let handle = self.inner.read().unwrap().panes.get(pane).cloned();
        handle.is_some_and(|handle| {
            handle
                .core
                .lock()
                .unwrap()
                .parser
                .screen()
                .bracketed_paste()
        })
    }

    fn output_quiet_for(&self, pane: &PaneId) -> Option<Duration> {
        let handle = self.inner.read().unwrap().panes.get(pane).cloned()?;
        let quiet = handle.core.lock().unwrap().last_output_at.elapsed();
        Some(quiet)
    }

    fn registration_changed(
        self: &Arc<Self>,
        pane: &PaneId,
        name: Option<&str>,
        kind: Option<&str>,
    ) {
        let Some(handle) = self.inner.read().unwrap().panes.get(pane).cloned() else {
            return;
        };
        handle
            .core
            .lock()
            .unwrap()
            .detect
            .set_registration(name, kind);
        detect_pane_now(self, &handle, false);
    }

    fn manifests_changed(self: &Arc<Self>) {
        let panes: Vec<_> = self.inner.read().unwrap().panes.values().cloned().collect();
        for handle in panes {
            handle.core.lock().unwrap().detect.invalidate();
            detect_pane_now(self, &handle, false);
        }
    }

    fn detection(&self, pane: &PaneId) -> Option<crate::detect::PaneDetection> {
        let handle = self.inner.read().unwrap().panes.get(pane).cloned()?;
        let manifests = self.agents.manifests();
        let core = handle.core.lock().unwrap();
        let reported = !core.parser.callbacks().program_records().is_empty();
        let snapshot = crate::detect::snapshot_from_screen(core.parser.screen());
        Some(core.detect.explain(&manifests, reported, &snapshot))
    }

    fn subscribe(&self) -> broadcast::Receiver<(Arc<Event>, Frame)> {
        self.events.subscribe()
    }

    fn mark_seen(self: &Arc<Self>, pane: &PaneId, reset: bool) {
        let Some(handle) = self.inner.read().unwrap().panes.get(pane).cloned() else {
            return;
        };
        handle.core.lock().unwrap().completion.mark_seen(reset);
        update_pane_activity(self, &handle);
    }

    fn resumes_command(&self, pane: &PaneId) -> bool {
        let handle = self.inner.read().unwrap().panes.get(pane).cloned();
        handle.is_some_and(|handle| handle.resume && !handle.command.argv.is_empty())
    }

    fn read_text(
        &self,
        pane: &PaneId,
        source: crate::agents::ReadSource,
        lines: Option<usize>,
        ansi: bool,
    ) -> Option<String> {
        let handle = self.inner.read().unwrap().panes.get(pane).cloned()?;
        let core = handle.core.lock().unwrap();
        Some(crate::agents::read_screen(
            core.parser.screen(),
            source,
            lines,
            ansi,
        ))
    }

    fn focus_pane(self: &Arc<Self>, pane: &PaneInfo) -> Result<()> {
        focus(self, Some(pane.session.to_string()), pane.id.as_str())
    }

    fn emit(&self, kind: &str, pane: &PaneInfo, data: serde_json::Value) {
        self.event_for(
            kind,
            Some(&pane.session),
            pane.window.as_ref(),
            Some(&pane.id),
            data,
        );
    }
}

fn automation_info_revision(automation: &crate::wire::AutomationInfo) -> u64 {
    let mut revision = 0x9e3779b97f4a7c15_u64;
    revision = mux_list_mix_bytes(revision, automation.id.as_bytes());
    revision = mux_list_mix_bytes(revision, automation.name.as_bytes());
    revision = mux_list_mix_bytes(revision, automation.event.as_bytes());
    revision = mux_list_mix_optional_str(revision, automation.session.as_deref());
    revision = mux_list_mix_u64(revision, u64::from(automation.once));
    revision = mux_list_mix_u64(revision, automation.command.len() as u64);
    for argument in &automation.command {
        revision = mux_list_mix_bytes(revision, argument.as_bytes());
    }
    revision = mux_list_mix_u64(revision, automation.runs);
    revision = mux_list_mix_u64(revision, u64::from(automation.last_exit_status.is_some()));
    if let Some(status) = automation.last_exit_status {
        revision = mux_list_mix_u64(revision, status as u32 as u64);
    }
    revision = mux_list_mix_optional_str(revision, automation.last_error.as_deref());
    revision
}

fn sorted_automations(
    automations: &BTreeMap<String, crate::wire::AutomationInfo>,
) -> Vec<crate::wire::AutomationInfo> {
    let mut automations: Vec<_> = automations.values().cloned().collect();
    automations.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    automations
}

fn list_automations(state: &Arc<ServerState>) -> Vec<crate::wire::AutomationInfo> {
    sorted_automations(&state.automations.read().unwrap())
}

fn list_automations_conditional(
    state: &Arc<ServerState>,
    since_revision: u64,
) -> crate::wire::AutomationListResult {
    let stored = state.automations.read().unwrap();
    let mut revision = 0xcbf29ce484222325_u64;
    revision = mux_list_mix_u64(revision, stored.len() as u64);
    for automation in stored.values() {
        revision = mux_list_mix_u64(revision, automation_info_revision(automation));
    }
    if since_revision == revision {
        return crate::wire::AutomationListResult {
            revision,
            unchanged: true,
            automations: Vec::new(),
        };
    }
    let mut entries: Vec<_> = stored.values().collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    crate::wire::AutomationListResult {
        revision,
        unchanged: false,
        automations: entries.into_iter().cloned().collect(),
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
    let mut clipboard = state.clipboard.write().unwrap();
    clipboard.revision = clipboard_revision(Some(&data));
    clipboard.data = Some(data);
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
    let clipboard = state.clipboard.read().unwrap().data.clone();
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

fn get_clipboard_conditional(
    state: &Arc<ServerState>,
    selection: Option<&str>,
    since_revision: u64,
) -> Result<Response> {
    if let Some(selection) = selection
        && !valid_clipboard_selection(selection)
    {
        bail!("clipboard selection must use only c, p, q, s, or digits 0 through 7");
    }
    let clipboard = state.clipboard.read().unwrap();
    let revision = clipboard.revision;
    if since_revision == revision {
        return Ok(Response::ClipboardPoll(crate::wire::ClipboardResult {
            revision,
            unchanged: true,
            contents: None,
        }));
    }
    let contents = clipboard.data.as_ref().map(|clipboard| ClipboardContents {
        selection: clipboard.selection.clone(),
        bytes_base64: clipboard.encoded.to_string(),
        byte_len: clipboard.byte_len,
        updated_at: clipboard.updated_at,
    });
    Ok(Response::ClipboardPoll(crate::wire::ClipboardResult {
        revision,
        unchanged: false,
        contents,
    }))
}

fn spawn_process(
    state: &Arc<ServerState>,
    session: &SessionId,
    spawn: &crate::wire::SpawnRequest,
    rows: u16,
    cols: u16,
    stream_output: Option<OutputSubscriber>,
) -> Result<Arc<PaneHandle>> {
    spawn_process_with_id(
        state,
        session,
        spawn,
        rows,
        cols,
        PaneId::new(),
        stream_output,
    )
}

#[cfg(target_os = "linux")]
fn duplicate_pty_master_for_output(master: &dyn MasterPty) -> Option<std::fs::File> {
    // Duplicate the existing PTY with F_DUPFD_CLOEXEC. Reopening /dev/fd
    // would allocate a new master, and pidfd_getfd can be denied in containers.
    filedescriptor::FileDescriptor::dup(&master.as_raw_fd()?)
        .ok()?
        .as_file()
        .ok()
}

fn spawn_process_with_id(
    state: &Arc<ServerState>,
    session: &SessionId,
    spawn: &crate::wire::SpawnRequest,
    rows: u16,
    cols: u16,
    id: PaneId,
    stream_output: Option<OutputSubscriber>,
) -> Result<Arc<PaneHandle>> {
    let pty = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| eyre!(err.to_string()))?;
    #[cfg(target_os = "linux")]
    let output_file = duplicate_pty_master_for_output(pty.master.as_ref());
    #[cfg(target_os = "macos")]
    let output_file = pty
        .master
        .as_raw_fd()
        .and_then(|fd| std::fs::File::open(format!("/dev/fd/{fd}")).ok());
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let output_file: Option<std::fs::File> = None;
    let output_pooled = output_file.is_some();
    let reader = if output_pooled {
        None
    } else {
        Some(
            pty.master
                .try_clone_reader()
                .map_err(|err| eyre!(err.to_string()))?,
        )
    };
    let writer = pty
        .master
        .take_writer()
        .map_err(|err| eyre!(err.to_string()))?;
    let command_spec = spawn.command_spec();
    let mut command = build_command(&command_spec)?;
    command.env("TERM", "xterm-256color");
    command.env("HL_MUX_SESSION", session.as_str());
    command.env("HL_MUX_PANE", id.as_str());
    let default_cwd = || {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
    };
    let is_windows_system_dir = |path: &Path| {
        if !cfg!(windows) {
            return false;
        }
        let lower = path.to_string_lossy().to_lowercase().replace('/', "\\");
        ["SystemRoot", "windir"].iter().any(|key| {
            std::env::var_os(key).is_some_and(|root| {
                let root = root.to_string_lossy().to_lowercase().replace('/', "\\");
                !root.is_empty()
                    && (lower == root
                        || lower.starts_with(&format!("{}\\", root.trim_end_matches('\\'))))
            })
        })
    };
    let effective_cwd = spawn
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| !is_windows_system_dir(path))
        .or_else(default_cwd);
    if let Some(cwd) = effective_cwd {
        command.cwd(cwd);
    }
    let child = pty
        .slave
        .spawn_command(command)
        .map_err(|err| eyre!(err.to_string()))?;
    drop(pty.slave);
    let pid = child.process_id();
    let killer = child.clone_killer();
    let input = PaneInput::new(writer);
    let journal_output = stream_output.is_some();
    let output_subscribers: Vec<_> = stream_output.into_iter().collect();
    let output_subscriber_count = output_subscribers.len();
    let handle = Arc::new(PaneHandle {
        id: id.clone(),
        session: PaneMutex::new(session.clone()),
        label: PaneMutex::new(spawn.label.clone()),
        cwd: spawn.cwd.clone(),
        pid,
        command: command_spec,
        keep_open: spawn.keep_open,
        resume: spawn.resume,
        scrollback: spawn.scrollback,
        core: PaneMutex::new(PaneCore {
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
            detect: Default::default(),
            completion: Default::default(),
        }),
        input: PaneMutex::new(Some(input)),
        master: PaneMutex::new(Some(pty.master)),
        killer: PaneMutex::new(Some(killer)),
        input_locked: AtomicBool::new(false),
        dirty: AtomicU64::new(1),
        activity_events_ready: AtomicBool::new(false),
        activity_publish_lock: PaneMutex::new(()),
        snapshot_epoch: Arc::clone(&state.snapshot_epoch),
        output_lock: PaneMutex::new(OutputSerialization::default()),
        output_subscribers: PaneMutex::new(output_subscribers),
        output_subscriber_count: AtomicUsize::new(output_subscriber_count),
        output_batch_pending: AtomicBool::new(false),
        output_flush_scheduled: AtomicBool::new(false),
        output_pooled: AtomicBool::new(output_pooled),
        stream_journal: PaneMutex::new(StreamJournal::default()),
        output_journal: Mutex::new(OutputJournal::new()),
        output_offset: AtomicU64::new(0),
        active_panes: Arc::clone(&state.active_panes),
        active_counted: AtomicBool::new(false),
    });
    if journal_output {
        handle.stream_journal.lock().unwrap().enable(0);
    }
    state
        .idle_schedule
        .push(Instant::now() + state.idle_timeout, 0, handle.id.clone());
    #[cfg(unix)]
    let mut reader = reader;
    #[cfg(unix)]
    if let Some(output_file) = output_file {
        let registration = PaneOutputRegistration {
            reader: output_file,
            pane: id.clone(),
            handle: Arc::clone(&handle),
            state: Arc::clone(state),
        };
        match state.output_queue.register(registration) {
            Ok(()) => {
                reader = None;
            }
            Err(registration) => {
                handle.output_pooled.store(false, Ordering::Release);
                reader = Some(Box::new(registration.0.reader));
            }
        }
    }
    if let Some(mut reader) = reader {
        let pane_for_read = id.clone();
        let handle_for_read = Arc::clone(&handle);
        let state_for_read = Arc::clone(state);
        std::thread::spawn(move || {
            let mut bytes = vec![0_u8; PTY_READ_BYTES];
            loop {
                let count = loop {
                    match reader.read(&mut bytes) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        result => break result,
                    }
                };
                let count = match count {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                process_pane_output(
                    &state_for_read,
                    &handle_for_read,
                    &pane_for_read,
                    &bytes[..count],
                );
            }
            finish_pane_output(&state_for_read, &handle_for_read, &pane_for_read);
        });
    }
    let registration = PaneReaperRegistration {
        child,
        pane: id.clone(),
        handle: Arc::clone(&handle),
        state: Arc::clone(state),
        keep_open: spawn.keep_open,
    };
    if let Err(std::sync::mpsc::SendError(mut registration)) = state.pane_reaper.send(registration)
    {
        let state = Arc::clone(&registration.state);
        let handle = Arc::clone(&registration.handle);
        let pane = registration.pane.clone();
        let keep_open = registration.keep_open;
        std::thread::spawn(move || {
            let status = registration.child.wait();
            let code = status.map(|status| status.exit_code() as i32).unwrap_or(1);
            note_pane_exited(&state, &handle, &pane, code, keep_open);
        });
    }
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

fn interactive_shell_args(shell: &Path) -> &'static [&'static str] {
    let name = shell.file_name();
    if !cfg!(windows) && name.is_some_and(|name| name == "zsh") {
        return &["-o", "nopromptsp"];
    }
    if cfg!(target_os = "macos") && name.is_some_and(|name| name == "bash") {
        return &["-l"];
    }
    &[]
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
        let mut command = CommandBuilder::new(shell.clone());
        for arg in interactive_shell_args(Path::new(&shell)) {
            command.arg(arg);
        }
        command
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
    stream_output: Option<OutputSubscriber>,
) -> Result<CreatedSession> {
    let session_id = SessionId::new();
    let window_id = WindowId::new();
    let pane = spawn_process(
        state,
        &session_id,
        &spawn,
        spawn.rows.unwrap_or(DEFAULT_ROWS),
        spawn.cols.unwrap_or(DEFAULT_COLS),
        stream_output,
    )?;
    let pane_id = pane.id.clone();
    let window = Window {
        id: window_id.clone(),
        label: window_label,
        layout: Layout::Pane(pane_id.clone()),
        focused: pane_id.clone(),
        previous_focused: None,
        zoomed: None,
    };
    let mut session = Session {
        id: session_id.clone(),
        label,
        windows: vec![window],
        window_target_index: WindowTargetIndex::default(),
        pane_window_index: hashbrown::HashMap::default(),
        active_window: 0,
        revision: 1,
        rows: spawn.rows.unwrap_or(DEFAULT_ROWS),
        cols: spawn.cols.unwrap_or(DEFAULT_COLS),
        fixed_viewport: false,
        viewport_update: Arc::default(),
    };
    session.rebuild_window_target_index();
    {
        let mut inner = state.inner.write().unwrap();
        inner.index_pane(&pane);
        inner.index_session(&session);
        pane.activate();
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

fn session_info(session: &Session) -> SessionInfo {
    let pane_ids = session
        .windows
        .iter()
        .flat_map(|window| window.layout.pane_ids())
        .collect::<Vec<_>>();
    SessionInfo {
        id: session.id.clone(),
        label: session.label.clone(),
        windows: session.windows.len(),
        panes: pane_ids.len(),
        pane_ids,
    }
}

fn list_sessions(state: &Arc<ServerState>) -> Vec<SessionInfo> {
    let inner = state.inner.read().unwrap();
    inner.sessions.values().map(session_info).collect()
}

fn session_list_entry_revision(
    cache: &mut HashMap<SessionId, (u64, u64)>,
    session: &Session,
) -> u64 {
    if let Some((revision, cached)) = cache.get(&session.id)
        && *revision == session.revision
    {
        return *cached;
    }
    let cached = session_info_revision(session);
    cache.insert(session.id.clone(), (session.revision, cached));
    cached
}

fn list_sessions_conditional(state: &Arc<ServerState>, since_revision: u64) -> SessionListResult {
    let inner = state.inner.read().unwrap();
    let mut revision = 0xcbf29ce484222325_u64;
    revision = mux_list_mix_u64(revision, inner.sessions.len() as u64);
    let mut cache = state.session_info_revision_cache.lock().unwrap();
    cache.retain(|id, _| inner.sessions.contains_key(id));
    for session in inner.sessions.values() {
        revision = revision.wrapping_add(session_list_entry_revision(&mut cache, session));
    }
    drop(cache);
    if since_revision == revision {
        return SessionListResult {
            revision,
            unchanged: true,
            sessions: Vec::new(),
        };
    }
    let sessions = inner.sessions.values().map(session_info).collect();
    SessionListResult {
        revision,
        unchanged: false,
        sessions,
    }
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
    Err(eyre!("no session selected; specify a session"))
}

fn indexed_window_matches(session: &Session, target: &str) -> Option<Vec<usize>> {
    if target.len() != 6 {
        return None;
    }
    let mut matches = Vec::new();
    if let Some(indexed) = session.window_target_index.get(target) {
        for index in indexed {
            if *index < session.windows.len() && !matches.contains(index) {
                matches.push(*index);
            }
        }
    }
    Some(matches)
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
    let matches: Vec<usize> = if let Some(indexed) = indexed_window_matches(session, target) {
        indexed
    } else {
        session
            .windows
            .iter()
            .enumerate()
            .filter(|(_, window)| {
                window.id.as_str() == target
                    || window.label.as_deref() == Some(target)
                    || matches_id(window.id.as_str(), target)
            })
            .map(|(index, _)| index)
            .collect()
    };
    match matches.len() {
        0 => Err(eyre!("window not found: {target}")),
        1 => Ok(matches[0]),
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
                    || pane.label.lock().unwrap().as_deref() == Some(target)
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
                session.rebuild_window_target_index();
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

fn build_session_inspection(
    idle_timeout: Duration,
    inner: &Inner,
    session: &Session,
) -> SessionInspection {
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
                panes.push(handle.info(idle_timeout, Some(window.id.clone())));
            }
        }
    }
    SessionInspection {
        session: session_info(session),
        active_window: session
            .windows
            .get(session.active_window)
            .map(|window| window.id.clone()),
        windows,
        panes,
    }
}

fn session_inspection_revision(inner: &Inner, session: &Session) -> u64 {
    let mut revision = 0xcbf29ce484222325_u64;
    revision = mux_list_mix_u64(revision, session_info_revision(session));
    revision = mux_list_mix_optional_str(
        revision,
        session
            .windows
            .get(session.active_window)
            .map(|window| window.id.as_str()),
    );
    revision = mux_list_mix_u64(revision, session.windows.len() as u64);
    for (index, window) in session.windows.iter().enumerate() {
        revision = mux_list_mix_u64(
            revision,
            window_info_revision(window, index == session.active_window),
        );
    }
    let pane_count: usize = session
        .windows
        .iter()
        .map(|window| window.layout.pane_ids().len())
        .sum();
    revision = mux_list_mix_u64(revision, pane_count as u64);
    for window in &session.windows {
        for pane_id in window.layout.pane_ids() {
            if let Some(pane) = inner.panes.get(&pane_id) {
                revision = mux_list_mix_u64(revision, pane_info_revision(pane, Some(&window.id)));
            }
        }
    }
    revision
}

fn inspect_session(state: &Arc<ServerState>, target: &str) -> Result<SessionInspection> {
    let id = resolve_session(state, (!target.is_empty()).then_some(target))?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&id)
        .ok_or_else(|| eyre!("session not found: {target}"))?;
    Ok(build_session_inspection(
        state.idle_timeout,
        &inner,
        session,
    ))
}

fn inspect_session_conditional(
    state: &Arc<ServerState>,
    target: &str,
    since_revision: u64,
) -> Result<SessionInspectionResult> {
    let id = resolve_session(state, (!target.is_empty()).then_some(target))?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&id)
        .ok_or_else(|| eyre!("session not found: {target}"))?;
    let revision = session_inspection_revision(&inner, session);
    if since_revision == revision {
        return Ok(SessionInspectionResult {
            revision,
            unchanged: true,
            inspection: None,
        });
    }
    Ok(SessionInspectionResult {
        revision,
        unchanged: false,
        inspection: Some(build_session_inspection(
            state.idle_timeout,
            &inner,
            session,
        )),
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
            state.remove_snapshot_frame(&id);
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
    stream_output: Option<OutputSubscriber>,
) -> Result<CreatedPane> {
    if !(1..=99).contains(&ratio) {
        bail!("--ratio must be between 1 and 99");
    }
    let session_id = resolve_session(state, session_target.as_deref())?;
    let pane = spawn_process(
        state,
        &session_id,
        &spawn,
        spawn.rows.unwrap_or(DEFAULT_ROWS),
        spawn.cols.unwrap_or(DEFAULT_COLS),
        stream_output,
    )?;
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
                    .pane_window_index
                    .get(&anchor)
                    .copied()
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
        session.rebuild_window_target_index();
        session.revision += 1;
        let revision = session.revision;
        inner.index_pane(&pane);
        pane.activate();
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
        let window = inner.sessions.get(&pane_session).and_then(|session| {
            session
                .pane_window_index
                .get(&pane.id)
                .map(|index| session.windows[*index].id.clone())
        });
        out.push((Arc::clone(pane), pane_session, window));
    }
    out.sort_by(|left, right| left.0.id.as_str().cmp(right.0.id.as_str()));
    Ok(out)
}

fn list_windows_conditional(
    state: &Arc<ServerState>,
    session_target: Option<String>,
    since_revision: u64,
) -> Result<WindowListResult> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    let mut revision = 0xcbf29ce484222325_u64;
    revision = mux_list_mix_bytes(revision, session.id.as_str().as_bytes());
    revision = mux_list_mix_u64(revision, session.windows.len() as u64);
    for (index, window) in session.windows.iter().enumerate() {
        revision = mux_list_mix_u64(
            revision,
            window_info_revision(window, index == session.active_window),
        );
    }
    if since_revision == revision {
        return Ok(WindowListResult {
            revision,
            unchanged: true,
            windows: Vec::new(),
        });
    }
    let windows = session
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
    Ok(WindowListResult {
        revision,
        unchanged: false,
        windows,
    })
}

fn mux_list_mix_bytes(mut revision: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        revision = (revision ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
    }
    revision
}

fn mux_list_mix_u64(revision: u64, value: u64) -> u64 {
    mux_list_mix_bytes(revision, &value.to_le_bytes())
}

fn mux_list_mix_optional_str(mut revision: u64, value: Option<&str>) -> u64 {
    revision = mux_list_mix_u64(revision, u64::from(value.is_some()));
    if let Some(value) = value {
        revision = mux_list_mix_bytes(revision, value.as_bytes());
    }
    revision
}

fn session_info_revision(session: &Session) -> u64 {
    let mut revision = 0x9e3779b97f4a7c15_u64;
    revision = mux_list_mix_bytes(revision, session.id.as_str().as_bytes());
    revision = mux_list_mix_optional_str(revision, session.label.as_deref());
    revision = mux_list_mix_u64(revision, session.windows.len() as u64);
    let mut panes = 0usize;
    for window in &session.windows {
        for pane in window.layout.pane_ids() {
            panes += 1;
            revision = mux_list_mix_bytes(revision, pane.as_str().as_bytes());
        }
    }
    mux_list_mix_u64(revision, panes as u64)
}

fn window_info_revision(window: &Window, active: bool) -> u64 {
    let mut revision = 0x9e3779b97f4a7c15_u64;
    revision = mux_list_mix_bytes(revision, window.id.as_str().as_bytes());
    revision = mux_list_mix_optional_str(revision, window.label.as_deref());
    revision = mux_list_mix_u64(revision, u64::from(active));
    revision = mux_list_mix_bytes(revision, window.focused.as_str().as_bytes());
    let panes = window.layout.pane_ids();
    revision = mux_list_mix_u64(revision, panes.len() as u64);
    for pane in panes {
        revision = mux_list_mix_bytes(revision, pane.as_str().as_bytes());
    }
    revision
}

fn pane_info_revision(pane: &Arc<PaneHandle>, window: Option<&WindowId>) -> u64 {
    let mut revision = 0x9e3779b97f4a7c15_u64;
    revision = mux_list_mix_bytes(revision, pane.id.as_str().as_bytes());
    revision = mux_list_mix_bytes(revision, pane.session_id().as_str().as_bytes());
    revision = mux_list_mix_optional_str(revision, window.map(|id| id.as_str()));
    revision = mux_list_mix_optional_str(revision, pane.label.lock().unwrap().as_deref());
    {
        let core = pane.core.lock().unwrap();
        let (status, status_code) = match core.status {
            PaneStatus::Running => (0_u64, 0_u64),
            PaneStatus::Exited(code) => (1_u64, code as u32 as u64),
            PaneStatus::Closed => (2_u64, 0_u64),
        };
        revision = mux_list_mix_u64(revision, status);
        revision = mux_list_mix_u64(revision, status_code);
        revision = mux_list_mix_u64(revision, u64::from(core.rows));
        revision = mux_list_mix_u64(revision, u64::from(core.cols));
        revision = mux_list_mix_u64(revision, core.output_bytes);
        revision = mux_list_mix_optional_str(revision, core.title.as_deref());
        revision = mux_list_mix_optional_str(revision, core.detect.name());
        revision = mux_list_mix_u64(revision, core.completion.revision());
    }
    mux_list_mix_u64(
        revision,
        u64::from(pane.input_locked.load(Ordering::Relaxed)),
    )
}

fn pane_list_scope(
    state: &Arc<ServerState>,
    session_target: Option<&str>,
) -> Result<Option<SessionId>> {
    let needs_session = session_target.is_some() || state.inner.read().unwrap().sessions.len() == 1;
    if needs_session {
        resolve_session(state, session_target).map(Some)
    } else {
        Ok(None)
    }
}

fn pane_list_revision(inner: &Inner, session_id: Option<&SessionId>) -> u64 {
    let mut revision = 0xcbf29ce484222325_u64;
    if let Some(session_id) = session_id {
        revision = mux_list_mix_bytes(revision, session_id.as_str().as_bytes());
    }
    let mut pane_count = 0_u64;
    for pane in inner.panes.values() {
        if session_id.is_some_and(|id| pane.session_id() != *id) {
            continue;
        }
        pane_count += 1;
        let window = inner.sessions.get(&pane.session_id()).and_then(|session| {
            session
                .windows
                .iter()
                .find(|window| window.layout.contains(&pane.id))
        });
        let pane_revision = pane_info_revision(pane, window.map(|window| &window.id));
        revision = revision.wrapping_add(pane_revision);
    }
    mux_list_mix_u64(revision, pane_count)
}

fn list_panes_conditional(
    state: &Arc<ServerState>,
    session_target: Option<String>,
    since_revision: u64,
) -> Result<PaneListResult> {
    let session_id = pane_list_scope(state, session_target.as_deref())?;
    let inner = state.inner.read().unwrap();
    let revision = pane_list_revision(&inner, session_id.as_ref());
    if since_revision == revision {
        return Ok(PaneListResult {
            revision,
            unchanged: true,
            panes: Vec::new(),
        });
    }
    let mut entries = Vec::new();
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
        entries.push((pane.clone(), window));
    }
    entries.sort_by(|(first, _), (second, _)| first.id.as_str().cmp(second.id.as_str()));
    drop(inner);
    let panes = entries
        .into_iter()
        .map(|(pane, window)| pane.info(state.idle_timeout, window))
        .collect();
    Ok(PaneListResult {
        revision,
        unchanged: false,
        panes,
    })
}

fn list_panes(state: &Arc<ServerState>, session_target: Option<String>) -> Result<Vec<PaneInfo>> {
    Ok(list_pane_handles(state, session_target)?
        .into_iter()
        .map(|(pane, session, window)| pane.info_with_session(state.idle_timeout, session, window))
        .collect())
}

fn list_pane_activities(
    state: &Arc<ServerState>,
    session_target: Option<String>,
) -> Result<Vec<PaneActivityInfo>> {
    Ok(list_pane_handles(state, session_target)?
        .into_iter()
        .map(|(pane, session, window)| {
            let mut info = pane.activity_info_with_session(state.idle_timeout, session, window);
            info.agent_name = state.agents.name(&info.id);
            info
        })
        .collect())
}

fn inspect_pane(
    state: &Arc<ServerState>,
    target: &str,
    session: Option<String>,
) -> Result<PaneInfo> {
    let pane = resolve_pane(state, Some(target), session.as_deref())?;
    let inner = state.inner.read().unwrap();
    let window = inner.sessions.get(&pane.session_id()).and_then(|session| {
        session
            .pane_window_index
            .get(&pane.id)
            .map(|index| session.windows[*index].id.clone())
    });
    Ok(pane.info(state.idle_timeout, window))
}

fn inspect_pane_conditional(
    state: &Arc<ServerState>,
    target: &str,
    session: Option<String>,
    since_revision: u64,
) -> Result<crate::wire::PaneInspectionResult> {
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
    let revision = pane_info_revision(&pane, window.as_ref());
    if since_revision == revision {
        return Ok(crate::wire::PaneInspectionResult {
            revision,
            unchanged: true,
            pane: None,
        });
    }
    Ok(crate::wire::PaneInspectionResult {
        revision,
        unchanged: false,
        pane: Some(pane.info(state.idle_timeout, window)),
    })
}

fn process_cwd(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|path| path.display().to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("/usr/sbin/lsof")
            .args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        output
            .stdout
            .split(|byte| *byte == b'\n')
            .filter_map(|line| line.strip_prefix(b"n"))
            .filter(|path| !path.is_empty())
            .find_map(unescape_lsof_path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "macos")]
fn unescape_lsof_path(bytes: &[u8]) -> Option<String> {
    fn hex(byte: u8) -> Option<u8> {
        match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        }
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let escaped = *bytes.get(index + 1)?;
        match escaped {
            b'\\' => {
                out.push(b'\\');
                index += 2;
            }
            b'n' => {
                out.push(b'\n');
                index += 2;
            }
            b'r' => {
                out.push(b'\r');
                index += 2;
            }
            b't' => {
                out.push(b'\t');
                index += 2;
            }
            b'x' => {
                let high = hex(*bytes.get(index + 2)?)?;
                let low = hex(*bytes.get(index + 3)?)?;
                out.push(high * 16 + low);
                index += 4;
            }
            _ => return None,
        }
    }
    Some(String::from_utf8_lossy(&out).into_owned())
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
        .pane_window_index
        .get(pane_id)
        .copied()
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
    session.rebuild_window_target_index();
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
    session.rebuild_window_target_index();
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
            .pane_window_index
            .get(&pane_id)
            .map(|index| source_session.windows[*index].id.clone())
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
        *pane.session.lock().unwrap() = target_session_id.clone();
        (
            source_window_id,
            target_session,
            source_empty,
            target_window_id.is_none(),
        )
    };

    resize_window_panes(state, &source_session_id, &source_window_id);
    let target_window_id = target_session
        .pane_window_index
        .get(&pane_id)
        .map(|index| target_session.windows[*index].id.clone())
        .ok_or_else(|| eyre!("moved pane is not placed in a window"))?;
    resize_window_panes(state, &target_session_id, &target_window_id);
    if source_empty && target_session_id != source_session_id {
        state.remove_snapshot_frame(&source_session_id);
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
        session.rebuild_window_target_index();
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
        let mut window_label = None;
        let mut session_label = None;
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
                window_label = window.label.clone();
                window_id = Some(window.id.clone());
                window_closed = true;
                if session.active_window >= session.windows.len() {
                    session.active_window = session.windows.len().saturating_sub(1);
                }
            }
            session.rebuild_window_target_index();
            session.revision += 1;
            close_session = session.windows.is_empty();
            if close_session {
                session_label = session.label.clone();
                inner.remove_session(&session_id);
                state.remove_snapshot_frame(&session_id);
            }
        }
        let removed = inner.panes.remove(pane_id);
        if let Some(removed) = removed {
            inner.unindex_pane(&removed);
            removed.deactivate();
            let status = removed.core.lock().unwrap().status.clone();
            let code = match status {
                PaneStatus::Exited(code) => Some(code),
                _ => None,
            };
            exit_status = code;
            let label = removed.label.lock().unwrap().clone();
            inner.insert_tombstone(pane_id.as_str().to_owned(), "pane".into(), code, label);
        }
        if window_closed && let Some(window_id) = window_id.as_ref() {
            inner.insert_tombstone(
                window_id.as_str().to_owned(),
                "window".into(),
                exit_status,
                window_label,
            );
        }
        if close_session {
            inner.insert_tombstone(
                session_id.as_str().to_owned(),
                "session".into(),
                exit_status,
                session_label,
            );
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
    state.note_persistent_mutation();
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

fn compress_stream_capture_bytes(
    bytes: Vec<u8>,
    compress: bool,
    zstd: bool,
) -> (Vec<u8>, Option<String>) {
    if !compress {
        return (bytes, None);
    }
    if zstd
        && bytes.len() >= OUTPUT_ZSTD_MIN_BYTES
        && let Some(compressed) =
            with_compressed_zstd_block(&bytes, OUTPUT_ZSTD_COMPRESSION_LEVEL, |compressed| {
                compressed.to_vec()
            })
    {
        return (compressed, Some("zstd".into()));
    }
    if let Some(compressed) = with_compressed_block(&bytes, |compressed| compressed.to_vec()) {
        return (compressed, Some("lz4".into()));
    }
    (bytes, None)
}

fn stream_capture_vt(parser: &vt100::Parser<PaneCallbacks>) -> Vec<u8> {
    let mut bytes = capture_vt_limited(parser.screen(), false, false, None);
    if let Some(title) = parser
        .callbacks()
        .title_state
        .as_ref()
        .and_then(|state| state.window_title.as_ref())
    {
        bytes.extend_from_slice(b"\x1b]2;");
        bytes.extend_from_slice(title);
        bytes.extend_from_slice(b"\x1b\\");
    }
    bytes
}

fn compress_capture_zstd(payload: &[u8]) -> Option<Vec<u8>> {
    with_compressed_zstd_block(payload, OUTPUT_ZSTD_COMPRESSION_LEVEL, |compressed| {
        compressed.to_vec()
    })
}

struct CaptureOptions {
    format: CaptureFormat,
    trim: bool,
    unwrap: bool,
    since_revision: Option<String>,
    lines: Option<usize>,
    zstd: bool,
}

#[allow(clippy::too_many_arguments)]
fn stream_pane(
    state: &Arc<ServerState>,
    pane_target: &str,
    session_target: Option<&str>,
    outgoing: OutputSubscriber,
    compress: bool,
    zstd: bool,
    since_output_offset: Option<u64>,
    after: Option<u64>,
    require_unwatched: bool,
) -> Result<wire::CaptureResult> {
    let resize = outgoing.rows.zip(outgoing.cols);
    let client_id = outgoing.id.clone();
    let pane_target = (!pane_target.is_empty()).then_some(pane_target);
    let session_target = session_target.filter(|target| !target.is_empty());
    let pane = resolve_pane(state, pane_target, session_target)?;
    let mut output = pane.output_lock.lock().unwrap();
    pane.flush_output_batch_locked(&mut output);
    if require_unwatched && pane.subscriber_count() > 0 {
        bail!("pane already has output subscribers");
    }
    if let Some((rows, cols)) = resize {
        pane.resize_for_client_locked(state.resize_policy, &client_id, rows, cols)?;
    }
    let core = pane.core.lock().unwrap();
    let current_output_offset = core.output_bytes;
    let (available_from, resumed, resumed_bytes) = {
        let journal = pane.stream_journal.lock().unwrap();
        let available_from = journal.available_from(current_output_offset);
        let resumed = after.is_some_and(|after| {
            after >= available_from
                && after <= current_output_offset
                && (after == current_output_offset || !journal.is_empty())
        });
        let resumed_bytes = after.filter(|_| resumed).map(|after| {
            let mut bytes = Vec::new();
            for part in journal.parts_after(after) {
                bytes.extend_from_slice(&part);
            }
            bytes
        });
        (available_from, resumed, resumed_bytes)
    };
    let status = core.status.clone();
    let scrollback_generation = core.parser.screen().scrollback_generation();
    let incremental = since_output_offset.filter(|_| !resumed).and_then(|since| {
        pane.output_journal
            .lock()
            .unwrap()
            .bytes_since(since, current_output_offset)
    });
    let (bytes, encoding, output_delta, scrollback_complete) = if let Some(bytes) = resumed_bytes {
        let (bytes, encoding) = compress_stream_capture_bytes(bytes, compress, zstd);
        (bytes, encoding, false, false)
    } else if let Some(bytes) = incremental {
        let (incremental_bytes, incremental_encoding) =
            compress_stream_capture_bytes(bytes, compress, zstd);
        if incremental_bytes.len() <= OUTPUT_INCREMENTAL_COMPARE_BYTES {
            (incremental_bytes, incremental_encoding, true, false)
        } else {
            let full_bytes = stream_capture_vt(&core.parser);
            let (full_bytes, full_encoding) =
                compress_stream_capture_bytes(full_bytes, compress, zstd);
            if incremental_bytes.len() <= full_bytes.len() {
                (incremental_bytes, incremental_encoding, true, false)
            } else {
                (full_bytes, full_encoding, false, true)
            }
        }
    } else {
        let bytes = stream_capture_vt(&core.parser);
        let (bytes, encoding) = compress_stream_capture_bytes(bytes, compress, zstd);
        (bytes, encoding, false, true)
    };
    drop(core);
    // output_lock makes the ownership check and subscription atomic. Subscribing
    // after the baseline also keeps resize output already represented in that
    // baseline out of the live stream.
    pane.subscribe_output(outgoing);
    drop(output);
    Ok(wire::CaptureResult {
        pane: pane.id.clone(),
        bytes_base64: String::new(),
        binary: false,
        binary_bytes: Some(Bytes::from(bytes)),
        encoding,
        status,
        revision: format!("stream:{}:{}", pane.id, pane.dirty.load(Ordering::Relaxed)),
        unchanged: false,
        output_offset: Some(current_output_offset),
        output_delta,
        available_from: Some(available_from),
        resumed,
        scrollback_complete,
        scrollback_generation: Some(scrollback_generation),
    })
}

fn capture(
    state: &Arc<ServerState>,
    pane: Option<String>,
    session: Option<String>,
    window: Option<String>,
    options: CaptureOptions,
) -> Result<wire::CaptureResult> {
    let CaptureOptions {
        format,
        trim,
        unwrap,
        since_revision,
        lines,
        zstd: capture_zstd,
    } = options;
    let pane = resolve_pane_with_window(
        state,
        pane.as_deref(),
        session.as_deref(),
        window.as_deref(),
    )?;
    let core = pane.core.lock().unwrap();
    let format_bits = match format {
        CaptureFormat::Text => 0,
        CaptureFormat::Vt => 1,
        CaptureFormat::Html => 2,
    };
    // Revisions are opaque to clients. They include pane identity and rendering
    // options so focus or capture-option changes cannot reuse an incompatible payload.
    let revision = format!(
        "{}:{}:{format_bits}:{}:{}:{}",
        pane.id,
        pane.dirty.load(Ordering::Relaxed),
        u8::from(trim),
        u8::from(unwrap),
        lines.map_or("all".into(), |lines| lines.to_string())
    );
    let unchanged = since_revision.as_deref() == Some(revision.as_str());
    let bytes = if unchanged {
        Vec::new()
    } else {
        match format {
            CaptureFormat::Text => {
                capture_text_limited(core.parser.screen(), trim, unwrap, lines).into_bytes()
            }
            CaptureFormat::Vt => capture_vt_limited(core.parser.screen(), trim, unwrap, lines),
            CaptureFormat::Html => {
                capture_html_limited(core.parser.screen(), trim, unwrap, lines).into_bytes()
            }
        }
    };
    let status = core.status.clone();
    let output_offset = core.output_bytes;
    drop(core);
    let mut encoding = None;
    let mut payload = bytes;
    if capture_zstd
        && let Some(compressed) = compress_capture_zstd(&payload)
        && compressed.len() < payload.len()
    {
        encoding = Some("zstd".into());
        payload = compressed;
    }
    Ok(wire::CaptureResult {
        pane: pane.id.clone(),
        bytes_base64: String::new(),
        binary: false,
        binary_bytes: Some(Bytes::from(payload)),
        encoding,
        status,
        revision,
        unchanged,
        output_offset: Some(output_offset),
        output_delta: false,
        available_from: None,
        resumed: false,
        scrollback_complete: matches!(format, CaptureFormat::Vt)
            && !trim
            && lines.is_none()
            && !unchanged,
        scrollback_generation: None,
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
    if let Some((session, window)) = update_focus(state, session_target, target)? {
        resize_window_panes(state, &session, &window);
    }
    Ok(())
}

fn mark_focused_pane_seen(state: &Arc<ServerState>, session_target: Option<&str>) {
    let Ok(session_id) = resolve_session(state, session_target) else {
        return;
    };
    let focused = {
        let inner = state.inner.read().unwrap();
        inner
            .sessions
            .get(&session_id)
            .and_then(|session| session.windows.get(session.active_window))
            .map(|window| window.focused.clone())
    };
    if let Some(pane) = focused {
        crate::agents::AgentHost::mark_seen(state, &pane, false);
    }
}

fn focus_named_pane(
    session: &SessionId,
    window: &mut Window,
    pane: &PaneId,
) -> Option<(SessionId, WindowId)> {
    let zoomed = window.zoomed.is_some();
    window.focus_pane(pane);
    (zoomed && window.zoomed.is_none()).then(|| (session.clone(), window.id.clone()))
}

fn update_focus(
    state: &Arc<ServerState>,
    session_target: Option<String>,
    target: &str,
) -> Result<Option<(SessionId, WindowId)>> {
    let session_id = resolve_session(state, session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let Inner {
        sessions,
        pane_target_index,
        panes,
        ..
    } = &mut *inner;
    let session = sessions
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
            session.revision += 1;
            return Ok(focus_named_pane(&session_id, window, &pane));
        }
        return Ok(None);
    }
    if target == "last-pane" {
        let window = &mut session.windows[session.active_window];
        let Some(previous) = window.previous_focused.clone() else {
            return Ok(None);
        };
        if !window.layout.contains(&previous) {
            window.previous_focused = None;
            return Ok(None);
        }
        if window.focused != previous {
            session.revision += 1;
            return Ok(focus_named_pane(&session_id, window, &previous));
        }
        return Ok(None);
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
            session.revision += 1;
            return Ok(focus_named_pane(&session_id, window, &panes[next]));
        }
        return Ok(None);
    }
    if let Ok(index) = target.parse::<usize>()
        && (1..=session.windows.len()).contains(&index)
    {
        session.active_window = index - 1;
        session.revision += 1;
        return Ok(None);
    }
    if target.len() == 6 {
        let window_matches = indexed_window_matches(session, target).unwrap_or_default();
        let mut pane_matches: Vec<PaneId> = Vec::new();
        if let Some(ids) = pane_target_index.get(target) {
            for id in ids {
                if pane_matches.contains(id) {
                    continue;
                }
                if let Some(pane) = panes.get(id)
                    && pane.session_id() == session_id
                    && matches_id(pane.id.as_str(), target)
                {
                    pane_matches.push(id.clone());
                }
            }
        }
        let best_window = window_matches.iter().min().copied();
        let mut best_pane: Option<(usize, PaneId)> = None;
        for pane_id in &pane_matches {
            if let Some(position) = session.pane_window_index.get(pane_id).copied()
                && best_pane
                    .as_ref()
                    .is_none_or(|(best_position, _)| position < *best_position)
            {
                best_pane = Some((position, pane_id.clone()));
            }
        }
        let pane_wins = match (&best_window, &best_pane) {
            (Some(window), Some((pane, _))) => pane < window,
            (None, Some(_)) => true,
            _ => false,
        };
        if pane_wins {
            let (window_index, _) = best_pane.unwrap();
            let pane = session.windows[window_index]
                .layout
                .pane_ids()
                .into_iter()
                .find(|id| pane_matches.contains(id));
            if let Some(pane) = pane {
                session.active_window = window_index;
                session.revision += 1;
                return Ok(focus_named_pane(
                    &session_id,
                    &mut session.windows[window_index],
                    &pane,
                ));
            }
        } else if let Some(window_index) = best_window {
            session.active_window = window_index;
            session.revision += 1;
            return Ok(None);
        }
    } else {
        for (window_index, window) in session.windows.iter().enumerate() {
            if window.id.as_str() == target
                || window.label.as_deref() == Some(target)
                || matches_id(window.id.as_str(), target)
            {
                session.active_window = window_index;
                session.revision += 1;
                return Ok(None);
            }
            let panes = window.layout.pane_ids();
            if let Some(pane) = panes.iter().find(|pane| matches_id(pane.as_str(), target)) {
                session.active_window = window_index;
                session.revision += 1;
                return Ok(focus_named_pane(
                    &session_id,
                    &mut session.windows[window_index],
                    pane,
                ));
            }
        }
    }
    drop(inner);
    let pane = resolve_pane(state, Some(target), session_target.as_deref())?;
    let mut inner = state.inner.write().unwrap();
    let pane_session = pane.session_id();
    let session = inner
        .sessions
        .get_mut(&pane_session)
        .ok_or_else(|| eyre!("session not found"))?;
    for (window_index, window) in session.windows.iter().enumerate() {
        if window.layout.contains(&pane.id) {
            session.active_window = window_index;
            session.revision += 1;
            return Ok(focus_named_pane(
                &pane_session,
                &mut session.windows[window_index],
                &pane.id,
            ));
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
    // Do not let a split/layout update apply stale dimensions after a pin.
    let Ok(update) = viewport_update_lock(state, session_id) else {
        return;
    };
    let _guard = update.lock().unwrap();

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
        let mut panes = Vec::new();
        window.visit_visible_rects(area, |pane, rect| {
            if let Some(handle) = inner.panes.get(pane) {
                panes.push((Arc::clone(handle), rect.rows.max(1), rect.cols.max(1)));
            }
        });
        panes
    };
    for (handle, rows, cols) in sizes {
        let _ = handle.resize(rows, cols);
    }
}

fn active_attachment_size(
    attachments: &BTreeMap<u64, AttachmentSize>,
    session: &SessionId,
    policy: ResizePolicy,
) -> Option<(u16, u16)> {
    let mut matching = attachments
        .values()
        .filter(|attachment| attachment.session == *session);
    match policy {
        ResizePolicy::ActiveClient => matching
            .next_back()
            .map(|attachment| (attachment.rows, attachment.cols)),
        ResizePolicy::Smallest => matching.fold(None, |smallest, attachment| {
            Some(match smallest {
                Some((rows, cols)) => (attachment.rows.min(rows), attachment.cols.min(cols)),
                None => (attachment.rows, attachment.cols),
            })
        }),
        ResizePolicy::Fixed => matching
            .next()
            .map(|attachment| (attachment.rows, attachment.cols)),
    }
}

fn apply_active_attachment_size(
    state: &Arc<ServerState>,
    session: &SessionId,
    attachments: &BTreeMap<u64, AttachmentSize>,
) -> Result<()> {
    if let Some((rows, cols)) = active_attachment_size(attachments, session, state.resize_policy) {
        apply_window_size(state, session, rows, cols)?;
    }
    Ok(())
}

fn register_attachment(
    state: &Arc<ServerState>,
    session: SessionId,
    client: &str,
    rows: u16,
    cols: u16,
) -> Result<u64> {
    let id = state.next_attachment.fetch_add(1, Ordering::Relaxed);
    let mut attachments = state.attachments.lock().unwrap();
    attachments.insert(
        id,
        AttachmentSize {
            session: session.clone(),
            client: client.to_owned(),
            rows,
            cols,
        },
    );
    if let Err(error) = apply_active_attachment_size(state, &session, &attachments) {
        attachments.remove(&id);
        return Err(error);
    }
    Ok(id)
}

fn unregister_attachment(state: &Arc<ServerState>, id: u64) {
    let mut attachments = state.attachments.lock().unwrap();
    let Some(removed) = attachments.remove(&id) else {
        return;
    };
    if let Err(error) = apply_active_attachment_size(state, &removed.session, &attachments) {
        tracingless_eprintln(format_args!(
            "could not restore mux attach size after detach: {error}\n"
        ));
    }
}

fn resize_attachment(
    state: &Arc<ServerState>,
    target: &str,
    client: &str,
    rows: u16,
    cols: u16,
) -> Result<()> {
    let session = resolve_session(state, (!target.is_empty()).then_some(target))?;
    let mut attachments = state.attachments.lock().unwrap();
    let updated = if let Some((_, attachment)) = attachments
        .iter_mut()
        .rfind(|(_, attachment)| attachment.session == session && attachment.client == client)
    {
        attachment.rows = rows;
        attachment.cols = cols;
        true
    } else {
        false
    };
    if updated {
        apply_active_attachment_size(state, &session, &attachments)
    } else {
        // Older clients and automation callers use AttachResize as a direct
        // session resize without holding an interactive attachment.
        apply_window_size(state, &session, rows, cols)
    }
}

fn attach(
    state: &Arc<ServerState>,
    target: &str,
    rows: u16,
    cols: u16,
    client: &str,
) -> Result<(AttachAccept, u64)> {
    let session_id = resolve_session(state, (!target.is_empty()).then_some(target))?;
    let attachment_id = register_attachment(state, session_id.clone(), client, rows, cols)?;
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(&session_id)
        .ok_or_else(|| eyre!("session not found"))?;
    Ok((
        AttachAccept {
            session: session_id,
            window: session
                .windows
                .get(session.active_window)
                .map(|window| window.id.clone()),
            revision: session.revision,
        },
        attachment_id,
    ))
}

fn session_viewport(state: &ServerState, id: &SessionId) -> Result<wire::SessionViewport> {
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(id)
        .ok_or_else(|| eyre!("session not found"))?;
    Ok(wire::SessionViewport {
        rows: session.rows,
        cols: session.cols,
        fixed: session.fixed_viewport,
    })
}

fn viewport_update_lock(state: &ServerState, id: &SessionId) -> Result<Arc<Mutex<()>>> {
    let inner = state.inner.read().unwrap();
    let session = inner
        .sessions
        .get(id)
        .ok_or_else(|| eyre!("session not found"))?;
    Ok(Arc::clone(&session.viewport_update))
}

fn set_session_viewport(
    state: &Arc<ServerState>,
    id: &SessionId,
    mode: wire::SessionViewportMode,
) -> Result<wire::SessionViewport> {
    let update = viewport_update_lock(state, id)?;
    let _guard = update.lock().unwrap();
    let fixed = match mode {
        wire::SessionViewportMode::Fixed { rows, cols } => {
            // An explicit pin is sticky and may resize every pane. Keep its
            // allocation bounded even when requested via the wire protocol.
            const MAX_PIN_DIMENSION: u16 = 512;
            if !(1..=MAX_PIN_DIMENSION).contains(&rows) || !(1..=MAX_PIN_DIMENSION).contains(&cols)
            {
                bail!("fixed viewport rows and columns must each be 1–512");
            }
            let viewport = session_viewport(state, id)?;
            if !viewport.fixed || (viewport.rows, viewport.cols) != (rows, cols) {
                resize_session_panes(state, id, rows, cols)?;
            }
            true
        }
        wire::SessionViewportMode::FollowClient => false,
    };
    let mut inner = state.inner.write().unwrap();
    let session = inner
        .sessions
        .get_mut(id)
        .ok_or_else(|| eyre!("session not found"))?;
    if session.fixed_viewport != fixed {
        session.fixed_viewport = fixed;
        session.revision += 1;
    }
    Ok(wire::SessionViewport {
        rows: session.rows,
        cols: session.cols,
        fixed,
    })
}

fn apply_window_size(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    rows: u16,
    cols: u16,
) -> Result<()> {
    let update = {
        let inner = state.inner.read().unwrap();
        let session = inner
            .sessions
            .get(session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        if rows == 0 || cols == 0 || session.fixed_viewport {
            return Ok(());
        }
        Arc::clone(&session.viewport_update)
    };
    let _guard = update.lock().unwrap();
    if session_viewport(state, session_id)?.fixed {
        return Ok(());
    }
    resize_session_panes(state, session_id, rows, cols)?;
    state.note_persistent_mutation();
    Ok(())
}

fn resize_session_panes(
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
        let mut sizes = HashMap::with_capacity(session.pane_window_index.len());
        for window in &session.windows {
            window.visit_visible_rects(area, |pane, rect| {
                if let Some(handle) = inner.panes.get(pane) {
                    sizes.insert(
                        pane,
                        (Arc::clone(handle), rect.rows.max(1), rect.cols.max(1)),
                    );
                }
            });
        }
        sizes.into_values().collect::<Vec<_>>()
    };
    for (handle, rows, cols) in panes {
        handle.resize(rows, cols)?;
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
        if target.len() == 6 {
            if kind_filter.is_none_or(|kind| kind == "pane") {
                for pane in indexed_pane_matches(&inner, target).unwrap_or_default() {
                    if session_filter
                        .as_ref()
                        .is_some_and(|session| pane.session_id() != *session)
                    {
                        continue;
                    }
                    let window = inner.sessions.get(&pane.session_id()).and_then(|session| {
                        session
                            .pane_window_index
                            .get(&pane.id)
                            .map(|index| session.windows[*index].id.clone())
                    });
                    matches.push(RenameMatch {
                        kind: "pane",
                        session: pane.session_id(),
                        window,
                        pane: Some(pane.id.clone()),
                        target: pane.id.as_str().to_owned(),
                    });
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
                    for index in indexed_window_matches(session, target).unwrap_or_default() {
                        let window = &session.windows[index];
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
            if kind_filter.is_none_or(|kind| kind == "session") {
                for id in indexed_session_matches(&inner, target).unwrap_or_default() {
                    if session_filter
                        .as_ref()
                        .is_some_and(|selected| id != *selected)
                    {
                        continue;
                    }
                    matches.push(RenameMatch {
                        kind: "session",
                        session: id.clone(),
                        window: None,
                        pane: None,
                        target: id.as_str().to_owned(),
                    });
                }
            }
        } else {
            if kind_filter.is_none_or(|kind| kind == "pane") {
                for pane in inner.panes.values() {
                    if session_filter
                        .as_ref()
                        .is_some_and(|session| pane.session_id() != *session)
                    {
                        continue;
                    }
                    if pane.id.as_str() == target
                        || pane.label.lock().unwrap().as_deref() == Some(target)
                        || matches_id(pane.id.as_str(), target)
                    {
                        let window = inner.sessions.get(&pane.session_id()).and_then(|session| {
                            session
                                .pane_window_index
                                .get(&pane.id)
                                .map(|index| session.windows[*index].id.clone())
                        });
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
                let old_label = pane.label.lock().unwrap().clone();
                *pane.label.lock().unwrap() = label.clone();
                inner.reindex_pane_label(&pane, old_label, label.clone());
                if let Some(session) = inner.sessions.get_mut(&selected.session) {
                    session.revision += 1;
                }
            }
            "window" => {
                let session = inner
                    .sessions
                    .get_mut(&selected.session)
                    .ok_or_else(|| eyre!("session closed before it could be renamed"))?;
                let window_index = session
                    .windows
                    .iter()
                    .position(|window| selected.window.as_ref() == Some(&window.id))
                    .ok_or_else(|| eyre!("window closed before it could be renamed"))?;
                let old_label = session.windows[window_index].label.clone();
                session.windows[window_index].label = label.clone();
                session.reindex_window_label(window_index, old_label, label.clone());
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

    let (waiter_id, waiter_key, receiver) =
        state.register_completion_waiter(&kind, &canonical_target);
    let recheck = target_state(&state, &canonical_target, None);
    if recheck.as_ref().is_none_or(|(_, _, done, _)| *done) {
        state.remove_completion_waiter(&waiter_key, waiter_id);
        return Ok(WaitResult {
            target,
            kind,
            exit_status: recheck
                .and_then(|(_, recheck_status, _, _)| recheck_status)
                .or(status),
            timed_out: false,
        });
    }

    let wait_target_name = canonical_target;
    let wait_kind = kind.clone();
    let wait = async move {
        match receiver.await {
            Ok(event_status) => Ok(WaitResult {
                target: wait_target_name,
                kind: wait_kind,
                exit_status: event_status.or(status),
                timed_out: false,
            }),
            Err(_) => Err(eyre!("server completion waiter closed")),
        }
    };
    if let Some(timeout_ms) = timeout_ms {
        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), wait).await {
            Ok(result) => result,
            Err(_) => {
                state.remove_completion_waiter(&waiter_key, waiter_id);
                Ok(WaitResult {
                    target,
                    kind,
                    exit_status: None,
                    timed_out: true,
                })
            }
        }
    } else {
        wait.await
    }
}

fn tombstone_target_state(
    inner: &Inner,
    target: &str,
) -> Option<(String, Option<i32>, bool, String)> {
    let mut newest: Option<(&String, &Tombstone)> = None;
    for (id, tombstone) in &inner.tombstones {
        if !(matches_id(id, target) || tombstone.label.as_deref() == Some(target)) {
            continue;
        }
        if newest.is_none_or(|(_, current)| tombstone.sequence > current.sequence) {
            newest = Some((id, tombstone));
        }
    }
    newest.map(|(id, tombstone)| (tombstone.kind.clone(), tombstone.status, true, id.clone()))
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
    let pane_matches: Vec<Arc<PaneHandle>> = if target.len() == 6 {
        indexed_pane_matches(&inner, target).unwrap_or_default()
    } else {
        inner
            .panes
            .values()
            .filter(|pane| {
                pane.id.as_str() == target
                    || matches_id(pane.id.as_str(), target)
                    || pane.label.lock().unwrap().as_deref() == Some(target)
            })
            .cloned()
            .collect()
    };
    for pane in pane_matches {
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
    if let Some(session) = inner.sessions.get(target) {
        return Some((
            "session".into(),
            None,
            false,
            session.id.as_str().to_owned(),
        ));
    }
    if target.len() == 6 {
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
            if let Some(positions) = indexed_window_matches(session, target)
                && let Some(index) = positions.iter().min()
            {
                return Some((
                    "window".into(),
                    None,
                    false,
                    session.windows[*index].id.as_str().to_owned(),
                ));
            }
        }
        let mut seen = Vec::new();
        if let Some(ids) = inner.tombstone_target_index.get(target) {
            for id in ids {
                if seen.contains(id) {
                    continue;
                }
                seen.push(id.clone());
                if let Some(tombstone) = inner.tombstones.get(id) {
                    return Some((tombstone.kind.clone(), tombstone.status, true, id.clone()));
                }
            }
        }
        return tombstone_target_state(&inner, target);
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
    tombstone_target_state(&inner, target)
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
fn bump_session_revision(state: &Arc<ServerState>, session_id: &SessionId) {
    if let Some(session) = state.inner.write().unwrap().sessions.get_mut(session_id) {
        session.revision += 1;
    }
}

fn window_for_pane(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    pane_id: &PaneId,
) -> Option<WindowId> {
    let inner = state.inner.read().unwrap();
    let session = inner.sessions.get(session_id)?;
    session
        .pane_window_index
        .get(pane_id)
        .map(|index| session.windows[*index].id.clone())
}

fn resolve_event_window(
    state: &Arc<ServerState>,
    session_filter: Option<&SessionId>,
    target: &str,
) -> Result<WindowId> {
    let numeric = target.parse::<usize>().is_ok();
    let inner = state.inner.read().unwrap();
    let matches: Vec<_> = inner
        .sessions
        .values()
        .filter(|session| session_filter.is_none_or(|id| session.id == *id))
        .flat_map(|session| &session.windows)
        .filter(|window| {
            window.id.as_str() == target
                || (!numeric && window.label.as_deref() == Some(target))
                || matches_id(window.id.as_str(), target)
        })
        .map(|window| window.id.clone())
        .collect();
    match matches.len() {
        1 => return Ok(matches[0].clone()),
        0 => {}
        _ => return Err(eyre!("window target is ambiguous: {target}")),
    }

    if numeric {
        let session_id = match session_filter {
            Some(session) => session.clone(),
            None if inner.sessions.len() == 1 => inner.sessions.values().next().unwrap().id.clone(),
            None => bail!("no session selected"),
        };
        let session = inner
            .sessions
            .get(&session_id)
            .ok_or_else(|| eyre!("session not found"))?;
        let index = resolve_window_in(session, Some(target))?;
        return Ok(session.windows[index].id.clone());
    }
    Err(eyre!("window not found: {target}"))
}

struct EventSubscriptionFilter {
    session: Option<SessionId>,
    pane: Option<PaneId>,
    window: Option<WindowId>,
    all: bool,
    kinds: Vec<String>,
}

impl EventSubscriptionFilter {
    fn matches_event(&self, state: &Arc<ServerState>, event: &Event) -> bool {
        self.matches_parts(
            state,
            &event.kind,
            event.session.as_ref(),
            event.window.as_ref(),
            event.pane.as_ref(),
        )
    }

    fn includes_journal_entry(&self, entry: &EventJournalEntry) -> bool {
        if !self.all && entry.kind.starts_with("client_") {
            return false;
        }
        if !event_kind_matches(&self.kinds, &entry.kind) {
            return false;
        }
        if self
            .session
            .as_ref()
            .is_some_and(|selected| entry.session.as_deref() != Some(selected))
        {
            return false;
        }
        if self
            .pane
            .as_ref()
            .is_some_and(|selected| entry.pane.as_deref() != Some(selected))
        {
            return false;
        }
        if let Some(selected_window) = self.window.as_ref() {
            match entry.window.as_ref() {
                Some(actual) => return actual.as_ref() == selected_window,
                None => return entry.session.is_some() && entry.pane.is_some(),
            }
        }
        true
    }

    fn matches_parts(
        &self,
        state: &Arc<ServerState>,
        kind: &str,
        session: Option<&SessionId>,
        window: Option<&WindowId>,
        pane: Option<&PaneId>,
    ) -> bool {
        if !self.all && kind.starts_with("client_") {
            return false;
        }
        if !event_kind_matches(&self.kinds, kind) {
            return false;
        }
        if self
            .session
            .as_ref()
            .is_some_and(|selected| session != Some(selected))
        {
            return false;
        }
        if self
            .pane
            .as_ref()
            .is_some_and(|selected| pane != Some(selected))
        {
            return false;
        }
        if let Some(selected_window) = self.window.as_ref() {
            let matches_window = match window {
                Some(actual) => actual == selected_window,
                None => match (session, pane) {
                    (Some(session), Some(pane)) => window_for_pane(state, session, pane)
                        .is_some_and(|actual| actual == *selected_window),
                    _ => false,
                },
            };
            if !matches_window {
                return false;
            }
        }
        true
    }
}

fn sync_control_frame(kind: &str, data: serde_json::Value) -> std::io::Result<Frame> {
    let mut event = Event::new(kind);
    event.data = data;
    wire::encode_event(&event)
}

struct EventSubscriptionSpec {
    session: Option<String>,
    pane: Option<String>,
    window: Option<String>,
    all: bool,
    kinds: Vec<String>,
    since_seq: Option<u64>,
    event_batch_zstd: bool,
}

const EVENT_REPLAY_BATCH_SIZE: usize = 256;
const EVENT_REPLAY_BATCH_BYTES: usize = 256 * 1024;

async fn flush_event_replay_batch(
    outgoing: &mpsc::Sender<Frame>,
    batch: &mut Vec<Frame>,
    compressed: bool,
    compressor: &mut Option<zstd::bulk::Compressor<'static>>,
) -> bool {
    if batch.is_empty() {
        return true;
    }
    let frames = std::mem::take(batch);
    if compressed && frames.len() > 1 {
        if compressor.is_none() {
            *compressor = zstd::bulk::Compressor::new(1).ok();
        }
        let raw_bytes: usize = frames.iter().map(|frame| frame.payload.len() + 5).sum();
        let encoded = compressor
            .as_mut()
            .and_then(|compressor| wire::encode_event_batch_zstd_with(compressor, &frames).ok());
        match encoded {
            Some(frame) if frame.payload.len() + 5 < raw_bytes => {
                return outgoing.send(frame).await.is_ok();
            }
            _ => {
                batch.extend(frames);
            }
        }
    } else {
        batch.extend(frames);
    }
    for frame in batch.drain(..) {
        if outgoing.send(frame).await.is_err() {
            return false;
        }
    }
    true
}

async fn replay_journal_entries(
    state: &Arc<ServerState>,
    filter: &EventSubscriptionFilter,
    entries: &[EventJournalEntry],
    outgoing: &mpsc::Sender<Frame>,
    compressed: bool,
) -> Option<usize> {
    let mut replayed = 0_usize;
    let mut batch = Vec::new();
    let mut batch_bytes = 0_usize;
    let mut compressor = None;
    for entry in entries {
        if !filter.matches_parts(
            state,
            &entry.kind,
            entry.session.as_deref(),
            entry.window.as_deref(),
            entry.pane.as_deref(),
        ) {
            continue;
        }
        replayed += 1;
        if compressed {
            let frame_bytes = entry.frame.payload.len() + 4;
            if (!batch.is_empty() && batch_bytes + frame_bytes > EVENT_REPLAY_BATCH_BYTES)
                || batch.len() == EVENT_REPLAY_BATCH_SIZE
            {
                if !flush_event_replay_batch(outgoing, &mut batch, compressed, &mut compressor)
                    .await
                {
                    return None;
                }
                batch_bytes = 0;
            }
            batch_bytes += frame_bytes;
            batch.push(entry.frame.clone());
        } else if outgoing.send(entry.frame.clone()).await.is_err() {
            return None;
        }
    }
    if compressed
        && !flush_event_replay_batch(outgoing, &mut batch, compressed, &mut compressor).await
    {
        return None;
    }
    Some(replayed)
}

fn subscribe_events(
    state: Arc<ServerState>,
    spec: EventSubscriptionSpec,
    outgoing: mpsc::Sender<Frame>,
) -> Result<()> {
    let EventSubscriptionSpec {
        session,
        pane,
        window,
        all,
        kinds,
        since_seq,
        event_batch_zstd,
    } = spec;
    let session_filter = session
        .map(|target| resolve_session(&state, Some(&target)))
        .transpose()?;
    let pane_filter = pane
        .map(|target| {
            resolve_pane(
                &state,
                Some(&target),
                session_filter.as_ref().map(|id| id.as_str()),
            )
            .map(|pane| pane.id.clone())
        })
        .transpose()?;
    let window_filter = window
        .map(|target| resolve_event_window(&state, session_filter.as_ref(), &target))
        .transpose()?;
    let filter = EventSubscriptionFilter {
        session: session_filter,
        pane: pane_filter,
        window: window_filter,
        all,
        kinds,
    };
    let mut events = state.events.subscribe();
    let initial_sync = since_seq.map(|after| {
        let sync = state
            .event_journal
            .lock()
            .unwrap()
            .sync_after_filtered(after, |entry| filter.includes_journal_entry(entry));
        (after, sync)
    });
    tokio::spawn(async move {
        let mut last_sequence = 0_u64;
        let mut dedupe_live = false;
        if let Some((after, sync)) = initial_sync {
            if sync.reset {
                let Ok(frame) = sync_control_frame(
                    "sync_reset",
                    serde_json::json!({
                        "requested_after_seq": after,
                        "oldest_sequence": sync.oldest_sequence,
                        "latest_sequence": sync.latest_sequence,
                    }),
                ) else {
                    return;
                };
                if outgoing.send(frame).await.is_err() {
                    return;
                }
            }
            let Some(replayed) =
                replay_journal_entries(&state, &filter, &sync.entries, &outgoing, event_batch_zstd)
                    .await
            else {
                return;
            };
            last_sequence = sync.latest_sequence;
            dedupe_live = true;
            let Ok(frame) = sync_control_frame(
                "sync_caught_up",
                serde_json::json!({
                    "requested_after_seq": after,
                    "replayed": replayed,
                    "oldest_sequence": sync.oldest_sequence,
                    "latest_sequence": sync.latest_sequence,
                    "reset": sync.reset,
                }),
            ) else {
                return;
            };
            if outgoing.send(frame).await.is_err() {
                return;
            }
        }
        loop {
            tokio::select! {
                _ = outgoing.closed() => break,
                event = events.recv() => match event {
                    Ok((event, frame)) => {
                        if dedupe_live && event.sequence != 0 && event.sequence <= last_sequence {
                            continue;
                        }
                        if event.sequence != 0 {
                            last_sequence = last_sequence.max(event.sequence);
                        }
                        if !filter.matches_event(&state, &event) {
                            continue;
                        }
                        if outgoing.send(frame).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let lagged_after = last_sequence;
                        let sync = state
                            .event_journal
                            .lock()
                            .unwrap()
                            .sync_after_filtered(lagged_after, |entry| {
                                filter.includes_journal_entry(entry)
                            });
                        last_sequence = sync.latest_sequence;
                        dedupe_live = true;
                        if sync.reset
                            && let Ok(frame) = sync_control_frame(
                                "sync_reset",
                                serde_json::json!({
                                    "requested_after_seq": lagged_after,
                                    "oldest_sequence": sync.oldest_sequence,
                                    "latest_sequence": sync.latest_sequence,
                                }),
                            )
                            && outgoing.send(frame).await.is_err()
                        {
                            return;
                        }
                        let Some(recovered) = replay_journal_entries(
                            &state,
                            &filter,
                            &sync.entries,
                            &outgoing,
                            event_batch_zstd,
                        )
                        .await
                        else {
                            return;
                        };
                        if let Ok(frame) = sync_control_frame(
                            "sync_recovered",
                            serde_json::json!({
                                "recovered": recovered,
                                "latest_sequence": sync.latest_sequence,
                            }),
                        ) {
                            let _ = outgoing.send(frame).await;
                        }
                    }
                }
            }
        }
    });
    Ok(())
}

type SnapshotCacheKey = (u64, WindowId, Vec<(PaneId, u64)>);

enum SnapshotBuild {
    Unchanged,
    Snapshot(Snapshot),
    CachedFrame(bytes::Bytes),
}

fn lookup_snapshot_frame(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    key: &SnapshotCacheKey,
) -> Option<bytes::Bytes> {
    let cache = state.snapshot_frames.lock().unwrap();
    match cache.get(session_id) {
        Some((cached_key, bytes)) if cached_key == key => Some(bytes.clone()),
        _ => None,
    }
}

fn cached_snapshot_frame(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    key: &SnapshotCacheKey,
    snapshot: &Snapshot,
) -> bytes::Bytes {
    let mut cache = state.snapshot_frames.lock().unwrap();
    if let Some((cached_key, bytes)) = cache.get(session_id)
        && cached_key == key
    {
        return bytes.clone();
    }
    let bytes = encode_snapshot(snapshot);
    cache.insert(session_id.clone(), (key.clone(), bytes.clone()));
    bytes
}

fn snapshot_checkpoint(state: &Arc<ServerState>, session_id: &SessionId) -> Option<(u64, u64)> {
    let revision = {
        let inner = state.inner.read().unwrap();
        inner.sessions.get(session_id)?.revision
    };
    Some((revision, state.snapshot_epoch.load(Ordering::SeqCst)))
}

pub async fn render_attached(
    state: Arc<ServerState>,
    session_id: SessionId,
    attachment_id: u64,
    outgoing: mpsc::Sender<Frame>,
    snapshot_lz4: bool,
    snapshot_zstd: bool,
    snapshot_delta: bool,
) {
    let cleanup_state = Arc::clone(&state);
    render_attached_inner(
        state,
        session_id,
        outgoing,
        snapshot_lz4,
        snapshot_zstd,
        snapshot_delta,
    )
    .await;
    unregister_attachment(&cleanup_state, attachment_id);
}

async fn render_attached_inner(
    state: Arc<ServerState>,
    session_id: SessionId,
    outgoing: mpsc::Sender<Frame>,
    snapshot_lz4: bool,
    snapshot_zstd: bool,
    snapshot_delta: bool,
) {
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(16));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last: Option<SnapshotCacheKey> = None;
    let mut last_checkpoint = None;
    let mut sent_snapshot: Option<Snapshot> = None;
    let mut zstd_compressor = if snapshot_zstd {
        snapshot_zstd_compressor()
    } else {
        None
    };
    loop {
        if outgoing.is_closed() {
            break;
        }
        interval.tick().await;
        let Some(checkpoint) = snapshot_checkpoint(&state, &session_id) else {
            break;
        };
        if last_checkpoint == Some(checkpoint) {
            continue;
        }
        match build_snapshot(&state, &session_id, last.as_ref()) {
            Some((cache_key, SnapshotBuild::Snapshot(snapshot))) => {
                let delta_payload = if snapshot_delta {
                    sent_snapshot
                        .as_ref()
                        .and_then(|previous| encode_snapshot_delta(previous, &snapshot))
                } else {
                    None
                };
                let (raw_kind, lz4_kind, zstd_kind, payload) = if let Some(payload) = delta_payload
                {
                    (
                        wire::FRAME_SNAPSHOT_DELTA,
                        wire::FRAME_SNAPSHOT_DELTA_LZ4,
                        wire::FRAME_SNAPSHOT_DELTA_ZSTD,
                        payload,
                    )
                } else {
                    (
                        wire::FRAME_SNAPSHOT,
                        wire::FRAME_SNAPSHOT_LZ4,
                        wire::FRAME_SNAPSHOT_ZSTD,
                        cached_snapshot_frame(&state, &session_id, &cache_key, &snapshot),
                    )
                };
                let zstd_compressed = zstd_compressor
                    .as_mut()
                    .and_then(|compressor| {
                        compress_encoded_snapshot_zstd_with(compressor, &payload)
                    })
                    .filter(|compressed| compressed.len() < payload.len());
                let frame = if let Some(compressed) = zstd_compressed {
                    Frame {
                        kind: zstd_kind,
                        payload: compressed,
                    }
                } else if snapshot_lz4 {
                    let compressed = compress_encoded_snapshot(&payload);
                    if compressed.len() < payload.len() {
                        Frame {
                            kind: lz4_kind,
                            payload: compressed,
                        }
                    } else {
                        Frame {
                            kind: raw_kind,
                            payload,
                        }
                    }
                } else {
                    Frame {
                        kind: raw_kind,
                        payload,
                    }
                };
                if outgoing.try_send(frame).is_ok() {
                    last = Some(cache_key);
                    last_checkpoint = Some(checkpoint);
                    sent_snapshot = Some(snapshot);
                } else {
                    // A congested client is already behind, so batch the next refresh
                    // into a newer delta instead of queueing every intermediate frame.
                    tokio::time::sleep(std::time::Duration::from_millis(32)).await;
                }
            }
            Some((cache_key, SnapshotBuild::CachedFrame(payload))) => {
                // Cached frames are shared across clients, so they are only available
                // as full snapshots; a client-specific delta chain restarts afterwards.
                let frame = Frame {
                    kind: wire::FRAME_SNAPSHOT,
                    payload,
                };
                if outgoing.try_send(frame).is_ok() {
                    last = Some(cache_key);
                    last_checkpoint = Some(checkpoint);
                    sent_snapshot = None;
                } else {
                    tokio::time::sleep(std::time::Duration::from_millis(16)).await;
                }
            }
            Some((cache_key, SnapshotBuild::Unchanged)) => {
                last = Some(cache_key);
                last_checkpoint = Some(checkpoint);
            }
            None => break,
        }
    }
}

fn build_snapshot(
    state: &Arc<ServerState>,
    session_id: &SessionId,
    unchanged_key: Option<&SnapshotCacheKey>,
) -> Option<(SnapshotCacheKey, SnapshotBuild)> {
    let (revision, window_id, session_label, window_label, focused, area, pane_handles) = {
        let inner = state.inner.read().unwrap();
        let session = inner.sessions.get(session_id)?;
        let window = session.windows.get(session.active_window)?;
        let area = Rect {
            x: 0,
            y: 0,
            cols: session.cols,
            rows: session.rows,
        };
        let pane_rects = if let Some(zoomed) = &window.zoomed {
            vec![(zoomed.clone(), area)]
        } else {
            layout_rects(&window.layout, area)
        };
        let mut pane_handles = Vec::with_capacity(pane_rects.len());
        for (pane_id, rect) in pane_rects {
            let handle = inner.panes.get(&pane_id).cloned()?;
            let pane_dirty = handle.dirty.load(Ordering::SeqCst);
            pane_handles.push((pane_id, rect, handle, pane_dirty));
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
            window.zoomed.as_ref().unwrap_or(&window.focused).clone(),
            area,
            pane_handles,
        )
    };
    let cache_key = (
        revision,
        window_id,
        pane_handles
            .iter()
            .map(|(pane_id, _, _, pane_dirty)| (pane_id.clone(), *pane_dirty))
            .collect(),
    );
    if unchanged_key == Some(&cache_key) {
        return Some((cache_key, SnapshotBuild::Unchanged));
    }
    if let Some(bytes) = lookup_snapshot_frame(state, session_id, &cache_key) {
        return Some((cache_key, SnapshotBuild::CachedFrame(bytes)));
    }
    let handles = pane_handles;
    let mut panes = Vec::with_capacity(handles.len());
    for (pane_id, rect, handle, pane_dirty) in handles {
        let mut core = handle.core.lock().unwrap();
        let rows = match &core.formatted_rows {
            Some(cache)
                if cache.dirty == pane_dirty
                    && cache.rows == core.rows
                    && cache.cols == core.cols =>
            {
                cache.lines.clone()
            }
            _ => {
                let rows = pane_rows(core.parser.screen(), core.cols, core.rows);
                core.formatted_rows = Some(Box::new(FormattedRowsCache {
                    dirty: pane_dirty,
                    rows: core.rows,
                    cols: core.cols,
                    lines: rows.clone(),
                }));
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
        cache_key,
        SnapshotBuild::Snapshot(Snapshot {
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

    fn stream_capture_with_metadata() -> wire::CaptureResult {
        wire::CaptureResult {
            pane: "pane:00000000-0000-0000-0000-000000000002".parse().unwrap(),
            bytes_base64: "cGF5bG9hZA==".into(),
            binary: false,
            binary_bytes: None,
            encoding: None,
            status: crate::model::PaneStatus::Running,
            revision: "stream-json:42".into(),
            unchanged: false,
            output_offset: Some(42),
            output_delta: false,
            available_from: Some(0),
            resumed: false,
            scrollback_complete: true,
            scrollback_generation: Some(1_234),
        }
    }

    async fn json_capture_for_capabilities(capabilities: &[String]) -> wire::CaptureResult {
        let (outgoing, mut incoming) = mpsc::channel(1);
        send_response_frame(
            outgoing,
            ClientCapabilities::new(capabilities),
            7,
            Ok(Response::Capture(stream_capture_with_metadata())),
        )
        .await;
        let frame = incoming.recv().await.unwrap();
        assert_eq!(frame.kind, wire::FRAME_RESPONSE);
        let envelope: wire::ResponseEnvelope = frame.parse_json().unwrap();
        let Some(Response::Capture(capture)) = envelope.response else {
            panic!("expected capture response");
        };
        capture
    }

    #[tokio::test]
    async fn stream_metadata_json_follows_capability_negotiation() {
        let legacy = json_capture_for_capabilities(&[]).await;
        assert_eq!(legacy.scrollback_generation, None);

        let negotiated =
            json_capture_for_capabilities(&[wire::CAPABILITY_STREAM_METADATA.into()]).await;
        assert_eq!(negotiated.scrollback_generation, Some(1_234));
    }

    #[cfg(unix)]
    #[test]
    fn pooled_output_batch_uses_original_flush_deadline() {
        let start = Instant::now();
        let batch = OutputBatchState {
            flush_at: Some(start),
            last_write: Some(start + OUTPUT_BATCH_IDLE),
            ..OutputBatchState::default()
        };
        assert_eq!(output_batch_flush_wait(&batch, start), (true, None));

        let batch = OutputBatchState {
            flush_at: Some(start + OUTPUT_BATCH_IDLE),
            last_write: Some(start + OUTPUT_BATCH_IDLE),
            ..OutputBatchState::default()
        };
        let (flush, wait) = output_batch_flush_wait(&batch, start);
        assert!(!flush);
        assert_eq!(wait, Some(OUTPUT_BATCH_IDLE));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_output_duplicate_reads_existing_pty_master() {
        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg("-c");
        command.arg("printf pooled");
        let mut child = pty.slave.spawn_command(command).unwrap();
        drop(pty.slave);
        let mut output = duplicate_pty_master_for_output(pty.master.as_ref()).unwrap();
        let timeout = rustix::event::Timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        let mut poll_fds = [rustix::event::PollFd::new(
            &output,
            rustix::event::PollFlags::IN,
        )];
        assert_eq!(rustix::event::poll(&mut poll_fds, Some(&timeout)), Ok(1));
        let mut bytes = [0_u8; 6];
        output.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"pooled");
        let _ = child.kill();
        let _ = child.wait();
    }

    struct SharedTestWriter {
        bytes: Arc<Mutex<Vec<u8>>>,
    }

    impl std::io::Write for SharedTestWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.bytes.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn pane_input_starts_writer_on_first_send_and_preserves_order() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let mut input = PaneInput::new(Box::new(SharedTestWriter {
            bytes: Arc::clone(&written),
        }));
        assert!(input.receiver.is_some());
        assert!(input.writer.is_some());

        input.send(bytes::Bytes::from_static(b"first")).unwrap();
        input.send(bytes::Bytes::from_static(b"second")).unwrap();
        assert!(input.receiver.is_none());
        assert!(input.writer.is_none());

        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if written.lock().unwrap().as_slice() == b"firstsecond" {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!(
            "input writer did not receive ordered bytes: {:?}",
            written.lock().unwrap()
        );
    }

    #[test]
    fn output_journal_is_bounded_in_bytes_and_blocks() {
        let mut journal = OutputJournal::new();
        for offset in 0..600_u64 {
            journal.insert(
                offset,
                1,
                OutputJournalEncoding::Raw,
                Bytes::from_static(b"x"),
            );
        }
        assert_eq!(journal.blocks.len(), OUTPUT_JOURNAL_BLOCKS);
        assert!(journal.bytes <= OUTPUT_JOURNAL_BYTES);
        assert_eq!(journal.bytes_since(88, 600).unwrap().len(), 512);
        assert!(journal.bytes_since(87, 600).is_none());
    }

    #[test]
    fn output_compression_workers_are_bounded_across_threads() {
        let input = b"compressible mux output worker line\n".repeat(512);
        std::thread::scope(|scope| {
            for _ in 0..32 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        assert!(with_compressed_block(&input, |_| {}).is_some());
                        assert!(with_compressed_zstd_block(&input, 1, |_| {}).is_some());
                    }
                });
            }
        });
        assert!(output_lz4_pool().lock().unwrap().len() <= OUTPUT_COMPRESSION_POOL_WORKERS);
        assert!(output_zstd_pool().lock().unwrap().len() <= OUTPUT_COMPRESSION_POOL_WORKERS);
    }

    #[tokio::test]
    async fn event_broadcasts_share_one_event_allocation() {
        let temp = tempfile::tempdir().unwrap();
        let state = Arc::new(ServerState::new_with_event_journal(
            temp.path().to_path_buf(),
            ServerStateOptions {
                endpoint: "test".into(),
                token: "token".into(),
                scrollback: 100,
                started: chrono::Utc::now(),
                node: NodeInfo::new("test"),
                tailscale_auth: false,
                resize_policy: ResizePolicy::ActiveClient,
                idle_timeout: Duration::from_millis(30_000),
            },
            crate::journal::EventJournalOptions::default(),
        ));
        let mut first = state.events.subscribe();
        let mut second = state.events.subscribe();
        state.event_for("test_event", None, None, None, serde_json::Value::Null);
        let first = first.recv().await.unwrap();
        let second = second.recv().await.unwrap();
        assert!(Arc::ptr_eq(&first.0, &second.0));
        let journaled = state
            .event_journal
            .lock()
            .unwrap()
            .frame_for_sequence(1)
            .unwrap();
        assert_eq!(first.1.payload, journaled.payload);
    }

    #[test]
    fn stale_memory_is_returned_while_refreshing_in_the_background() {
        let temp = tempfile::tempdir().unwrap();
        let state = ServerState::new(
            temp.path().to_path_buf(),
            ServerStateOptions {
                endpoint: "test".into(),
                token: "token".into(),
                scrollback: 100,
                started: chrono::Utc::now(),
                node: NodeInfo::new("test"),
                tailscale_auth: false,
                resize_policy: ResizePolicy::ActiveClient,
                idle_timeout: Duration::from_millis(30_000),
            },
        );
        *state.memory_cache.lock().unwrap() = Some((
            std::time::Instant::now() - std::time::Duration::from_secs(2),
            1234,
        ));
        state.memory_refreshing.store(true, Ordering::Relaxed);
        assert_eq!(state.memory_bytes(), Some(1234));
        assert!(state.memory_refreshing.load(Ordering::Relaxed));
    }

    #[test]
    fn snapshot_frames_are_shared_by_session_dirty_version() {
        let temp = tempfile::tempdir().unwrap();
        let state = Arc::new(ServerState::new_with_event_journal(
            temp.path().to_path_buf(),
            ServerStateOptions {
                endpoint: "test".into(),
                token: "token".into(),
                scrollback: 100,
                started: chrono::Utc::now(),
                node: NodeInfo::new("test"),
                tailscale_auth: false,
                resize_policy: ResizePolicy::ActiveClient,
                idle_timeout: Duration::from_millis(30_000),
            },
            crate::journal::EventJournalOptions::default(),
        ));
        let session = SessionId::new();
        let snapshot = Snapshot {
            revision: 1,
            cols: 80,
            rows: 24,
            session_label: "test".into(),
            window_label: "main".into(),
            panes: Vec::new(),
        };
        let first_key = (1, WindowId::new(), Vec::new());
        let second_key = first_key.clone();
        let first = cached_snapshot_frame(&state, &session, &first_key, &snapshot);
        let second = cached_snapshot_frame(&state, &session, &second_key, &snapshot);
        assert_eq!(first.as_ptr(), second.as_ptr());
        let third_key = (2, WindowId::new(), Vec::new());
        let third = cached_snapshot_frame(&state, &session, &third_key, &snapshot);
        assert_ne!(first.as_ptr(), third.as_ptr());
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
    fn stream_capture_replays_window_title() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 20, 0, PaneCallbacks::default());
        parser.process(b"\x1b]0;build shell\x07visible");
        let capture = stream_capture_vt(&parser);
        let mut restored = vt100::Parser::new_with_callbacks(4, 20, 0, PaneCallbacks::default());
        restored.process(&capture);
        assert_eq!(
            restored.callbacks().title(),
            Some(Some(b"build shell".to_vec()))
        );
        assert!(restored.screen().contents().contains("visible"));
    }

    #[test]
    fn window_titles_can_be_pushed_and_restored() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b]0;first\x07\x1b[22;2t\x1b]0;second\x07\x1b[23;2t");
        assert_eq!(parser.callbacks().title(), Some(Some(b"first".to_vec())));
    }

    #[test]
    fn window_titles_support_terminfo_stack_parameters() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b]0;first\x07\x1b[22;2;0t\x1b]0;second\x07\x1b[23;2;0t");
        assert_eq!(parser.callbacks().title(), Some(Some(b"first".to_vec())));
    }

    #[test]
    fn icon_title_restore_does_not_replace_the_window_title() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(
            b"\x1b]2;first window\x07\x1b]1;first icon\x07\x1b[22;1t\x1b]1;second icon\x07\x1b]2;second window\x07\x1b[23;1t",
        );
        assert_eq!(
            parser.callbacks().title(),
            Some(Some(b"second window".to_vec()))
        );
    }

    #[test]
    fn unset_window_titles_restore_as_unset() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(b"\x1b[22;2t\x1b]0;temporary\x07\x1b[23;2t");
        assert_eq!(parser.callbacks().title(), Some(None));
    }

    #[test]
    fn window_title_save_stack_is_bounded() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        for _ in 0..TITLE_SLOTS + 8 {
            parser.process(b"\x1b[22;2t");
        }
        assert_eq!(
            parser
                .callbacks()
                .title_state
                .as_ref()
                .unwrap()
                .stack
                .entries
                .len(),
            TITLE_SLOTS
        );
    }

    #[test]
    fn numbered_window_title_saves_update_the_stack() {
        let mut parser = vt100::Parser::new_with_callbacks(4, 8, 0, PaneCallbacks::default());
        parser.process(
            b"\x1b]0;first\x07\x1b[22;2t\x1b]0;replacement\x07\x1b[22;2;1t\x1b]0;temporary\x07\x1b[23;2t",
        );
        assert_eq!(
            parser.callbacks().title(),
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
            parser.callbacks().title(),
            Some(Some(b"first window".to_vec()))
        );
    }

    #[test]
    fn clipboard_revisions_hash_the_returned_contents() {
        let first = clipboard_data("c".into(), "Zmlyc3Q=").unwrap();
        let second = clipboard_data("c".into(), "c2Vjb25k").unwrap();
        assert_ne!(clipboard_revision(Some(&first)), 1);
        assert_ne!(
            clipboard_revision(Some(&first)),
            clipboard_revision(Some(&second))
        );
        assert_eq!(clipboard_revision(None), 1);
    }

    #[test]
    fn osc52_paste_replies_with_the_shared_clipboard() {
        let clipboard = Arc::new(RwLock::new(ClipboardStore {
            data: Some(clipboard_data("c".into(), "cGFzdGUgbWU=").unwrap()),
            revision: 1,
        }));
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
        let clipboard = Arc::new(RwLock::new(ClipboardStore::default()));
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
        assert!(clipboard.read().unwrap().data.is_none());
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
    fn macos_bash_shells_start_as_login_shells() {
        let command = build_command(&crate::model::CommandSpec {
            argv: Vec::new(),
            shell: Some("/bin/bash".into()),
            shell_none: false,
            interactive: false,
            env: Vec::new(),
        })
        .unwrap();
        let has_login = command.get_argv().iter().any(|arg| arg == "-l");
        assert_eq!(has_login, cfg!(target_os = "macos"));
    }

    #[test]
    fn zsh_shells_disable_the_prompt_spacer() {
        let command = build_command(&crate::model::CommandSpec {
            argv: Vec::new(),
            shell: Some("/bin/zsh".into()),
            shell_none: false,
            interactive: false,
            env: Vec::new(),
        })
        .unwrap();
        let args: Vec<_> = command
            .get_argv()
            .iter()
            .skip(1)
            .map(|arg| arg.to_string_lossy())
            .collect();
        if cfg!(windows) {
            assert!(args.is_empty());
        } else {
            assert_eq!(args, ["-o", "nopromptsp"]);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_reports_process_memory_and_current_directory() {
        assert!(rss_bytes().is_some());
        assert!(process_cwd(std::process::id()).is_some());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn lsof_path_unescaping_preserves_bytes() {
        assert_eq!(
            unescape_lsof_path(b"/tmp/caf\\xc3\\xa9/back\\\\slash"),
            Some("/tmp/caf\u{e9}/back\\slash".to_owned())
        );
        assert_eq!(
            unescape_lsof_path(b"/tmp/new\\nline"),
            Some("/tmp/new\nline".to_owned())
        );
        assert_eq!(unescape_lsof_path(b"/tmp/bad\\q"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_current_directory_preserves_unicode_paths() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("caf\u{e9}");
        std::fs::create_dir(&cwd).unwrap();
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 5"])
            .current_dir(&cwd)
            .spawn()
            .unwrap();
        let reported = process_cwd(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            reported.as_deref().map(Path::new),
            std::fs::canonicalize(&cwd).ok().as_deref()
        );
    }

    #[test]
    fn stream_journal_keeps_a_bounded_contiguous_tail() {
        let mut journal = StreamJournal::default();
        journal.enable(0);
        journal.push(0, &vec![b'a'; 40_000]);
        journal.push(40_000, &vec![b'b'; 40_000]);
        assert_eq!(journal.available_from(80_000), 14_464);
        let parts = journal.parts_after(32_000);
        assert_eq!(parts.iter().map(|part| part.len()).sum::<usize>(), 48_000);
        assert!(parts.concat()[..8_000].iter().all(|byte| *byte == b'a'));
        assert!(parts.concat()[8_000..].iter().all(|byte| *byte == b'b'));
    }

    #[test]
    fn stream_journal_coalesces_small_chunks_in_order() {
        let mut journal = StreamJournal::default();
        journal.enable(3);
        journal.push(3, b"abc");
        journal.push(6, b"def");
        journal.push(9, b"ghij");
        let parts = journal.parts_after(4);
        assert_eq!(parts.concat(), b"bcdefghij");
    }

    #[test]
    fn compressed_stream_tails_reuse_storage_without_overwriting_history() {
        let mut journal = StreamJournal::default();
        journal.enable(0);
        for offset in (0..4096).step_by(512) {
            journal.push(offset, &[b'a'; 512]);
        }
        assert!(journal.tail.is_empty());
        assert!(journal.tail.capacity() >= 4096);
        journal.push(4096, b"next");
        assert_eq!(journal.parts_after(4092).concat(), b"aaaanext");
    }

    #[test]
    fn stream_journal_compresses_large_repetitive_chunks() {
        let mut journal = StreamJournal::default();
        journal.enable(0);
        journal.push(0, &vec![b'a'; 40_000]);
        assert!(
            journal
                .chunks
                .iter()
                .any(|chunk| matches!(chunk, StreamJournalChunk::Compressed { .. }))
        );
        assert_eq!(journal.parts_after(20_000).concat(), vec![b'a'; 20_000]);
    }

    #[test]
    fn stream_journal_restarts_after_a_sequence_gap() {
        let mut journal = StreamJournal::default();
        journal.enable(0);
        journal.push(0, b"0123456789");
        journal.push(105, b"abcde");
        assert_eq!(journal.available_from(110), 105);
        assert_eq!(journal.parts_after(106).concat(), b"bcde");
    }

    #[test]
    fn compressible_output_frames_use_zstd_with_large_savings() {
        let pane = PaneId::new();
        let bytes = vec![b'x'; 4096];
        let frame =
            compressed_output_seq_frame(&pane, 7, &bytes, OutputCompression::Zstd, false).unwrap();
        assert_eq!(frame.kind, wire::FRAME_OUTPUT_V2_ZSTD);
        let (id, offset, compressed) = wire::decode_output_seq(&frame.payload).unwrap();
        assert_eq!(id, pane.as_str());
        assert_eq!(offset, 7);
        assert!(compressed.len() * 100 < bytes.len());
        let decoded = wire::decode_zstd_frame(&compressed, wire::MAX_OUTPUT_ZSTD_BYTES).unwrap();
        assert_eq!(decoded, bytes);
        assert!(
            compressed_output_seq_frame(&pane, 7, b"small", OutputCompression::Zstd, false)
                .is_none()
        );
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
        let record = callbacks.program_records().get("").unwrap();
        assert_eq!(record.state, crate::model::ProgramState::Blocked);
        assert_eq!(
            record.kind,
            Some(crate::model::ProgramBlockedKind::Permission)
        );
        assert_eq!(record.progress, Some(42));
        assert_eq!(record.app.as_deref(), Some("terraform"));
        assert_eq!(record.message.as_deref(), Some("Apply?"));
        assert!(callbacks.program_status.as_ref().unwrap().changed);

        callbacks.program_status.as_deref_mut().unwrap().changed = false;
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
        assert_eq!(parser.callbacks().program_records().len(), 2);
        parser.process(b"\x1b]133;A\x07");
        assert!(parser.callbacks().program_records().is_empty());

        parser.process(b"\x1b]7501;state=done:id=build\x07");
        parser.process(b"\x1b]7501;state=error:id=build/test\x07");
        parser.process(b"\x1b]133;A\x07");
        assert_eq!(parser.callbacks().program_records().len(), 2);
        parser.process(b"\x1b]7501;state=clear:id=build\x07");
        assert!(parser.callbacks().program_records().is_empty());

        parser.process(b"\x1b]7501;state=idle:msg=Cg==\x07");
        assert!(parser.callbacks().program_records().is_empty());

        parser.process(b"\x1b]7501;state=done:id=build\x07");
        parser.process(b"\x1bc");
        assert!(parser.callbacks().program_records().is_empty());

        parser.process(b"\x1b]7501;state=idle:app=cargo:id=build\x07");
        parser.process(b"\x1b]7501;state=working:id=build/test\x07");
        let records = program_records_with_inherited_apps(parser.callbacks().program_records());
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
        assert!(parser.callbacks().program_records().is_empty());

        let oversized = format!("\x1b]7501;state=idle:app={}\x07", "a".repeat(4087));
        parser.process(oversized.as_bytes());
        assert!(parser.callbacks().program_records().is_empty());

        for index in 0..257 {
            parser.process(format!("\x1b]7501;state=idle:id=record-{index}\x07").as_bytes());
        }
        assert_eq!(parser.callbacks().program_records().len(), 256);
        assert!(
            !parser
                .callbacks()
                .program_records()
                .contains_key("record-0")
        );
        assert!(
            parser
                .callbacks()
                .program_records()
                .contains_key("record-256")
        );

        parser.process(b"\x1b]7501;state=idle:id=record-1\x07");
        parser.process(b"\x1b]7501;state=idle:id=record-257\x07");
        assert!(
            parser
                .callbacks()
                .program_records()
                .contains_key("record-1")
        );
        assert!(
            !parser
                .callbacks()
                .program_records()
                .contains_key("record-2")
        );
        assert!(
            parser
                .callbacks()
                .program_records()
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
            detect: Default::default(),
            completion: Default::default(),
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
            detect: Default::default(),
            completion: Default::default(),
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
            detect: Default::default(),
            completion: Default::default(),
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
            detect: Default::default(),
            completion: Default::default(),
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
            detect: Default::default(),
            completion: Default::default(),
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
    fn duplicate_restored_panes_belong_to_the_newest_backup() {
        let older_session = SessionId::new();
        let newer_session = SessionId::new();
        let moved = PaneId::new();
        let older_only = PaneId::new();
        let newer_only = PaneId::new();
        let pane = |id: PaneId| StoredPane {
            id,
            label: None,
            cwd: None,
            command: CommandSpec::default(),
            keep_open: false,
            resume: true,
            scrollback: None,
            input_locked: false,
            running: true,
        };
        let file = |session: SessionId, panes: Vec<StoredPane>, modified| StoredSessionFile {
            record: StoredSession {
                magic: SESSION_STORE_MAGIC,
                version: SESSION_STORE_VERSION,
                id: session,
                label: None,
                active_window: WindowId::new(),
                revision: 0,
                rows: 24,
                cols: 80,
                windows: Vec::new(),
                panes,
            },
            fixed_viewport: false,
            modified,
        };
        let start = std::time::SystemTime::UNIX_EPOCH;
        let mut files = vec![
            file(
                older_session.clone(),
                vec![pane(moved.clone()), pane(older_only.clone())],
                start,
            ),
            file(
                newer_session.clone(),
                vec![pane(moved.clone()), pane(newer_only.clone())],
                start + std::time::Duration::from_millis(1),
            ),
        ];

        retain_newest_duplicate_pane_owners(&mut files);

        let older_panes: Vec<_> = files[0]
            .record
            .panes
            .iter()
            .map(|pane| pane.id.clone())
            .collect();
        let newer_panes: Vec<_> = files[1]
            .record
            .panes
            .iter()
            .map(|pane| pane.id.clone())
            .collect();
        assert_eq!(older_panes, vec![older_only]);
        assert_eq!(newer_panes, vec![moved, newer_only]);
    }

    #[test]
    fn numeric_window_short_ids_resolve_before_positions() {
        let temp = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(ServerState::new_with_event_journal(
            temp.path().to_path_buf(),
            ServerStateOptions {
                endpoint: "tcp://127.0.0.1:1".into(),
                token: "token".into(),
                scrollback: 100,
                started: chrono::Utc::now(),
                node: NodeInfo::new("test"),
                tailscale_auth: false,
                resize_policy: ResizePolicy::ActiveClient,
                idle_timeout: Duration::from_millis(30_000),
            },
            crate::journal::EventJournalOptions::default(),
        ));
        let pane: PaneId = "pane:test".parse().unwrap();
        let window: WindowId = "window:00000000-0000-0000-0000-000000123456"
            .parse()
            .unwrap();
        for (session_index, window_id) in [
            "window:00000000-0000-0000-0000-000000abcdef",
            window.as_str(),
        ]
        .into_iter()
        .enumerate()
        {
            let session: SessionId = format!("session:test{session_index}").parse().unwrap();
            let mut session_state = Session {
                id: session.clone(),
                label: None,
                windows: vec![Window {
                    id: window_id.parse().unwrap(),
                    label: None,
                    layout: Layout::Pane(pane.clone()),
                    focused: pane.clone(),
                    previous_focused: None,
                    zoomed: None,
                }],
                window_target_index: WindowTargetIndex::default(),
                pane_window_index: hashbrown::HashMap::default(),
                active_window: 0,
                revision: 0,
                rows: 24,
                cols: 80,
                fixed_viewport: false,
                viewport_update: Arc::default(),
            };
            session_state.rebuild_window_target_index();
            state
                .inner
                .write()
                .unwrap()
                .sessions
                .insert(session, session_state);
        }

        assert_eq!(
            resolve_event_window(&state, None, "123456")
                .unwrap()
                .as_str(),
            window.as_str()
        );
    }

    #[tokio::test]
    async fn subscriptions_stop_when_client_channel_closes() {
        let temp = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(ServerState::new_with_event_journal(
            temp.path().to_path_buf(),
            ServerStateOptions {
                endpoint: "tcp://127.0.0.1:1".into(),
                token: "token".into(),
                scrollback: 100,
                started: chrono::Utc::now(),
                node: NodeInfo::new("test"),
                tailscale_auth: false,
                resize_policy: ResizePolicy::ActiveClient,
                idle_timeout: Duration::from_millis(30_000),
            },
            crate::journal::EventJournalOptions::default(),
        ));
        let before = state.events.receiver_count();
        let (outgoing, incoming) = mpsc::channel(1);
        subscribe_events(
            state.clone(),
            EventSubscriptionSpec {
                session: None,
                pane: None,
                window: None,
                all: false,
                kinds: Vec::new(),
                since_seq: None,
                event_batch_zstd: false,
            },
            outgoing,
        )
        .unwrap();
        assert_eq!(state.events.receiver_count(), before + 1);

        drop(incoming);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while state.events.receiver_count() != before {
            assert!(std::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    #[tokio::test]
    async fn lagged_subscription_does_not_repeat_events() {
        let temp = tempfile::tempdir().unwrap();
        let state = std::sync::Arc::new(ServerState::new_with_event_journal(
            temp.path().to_path_buf(),
            ServerStateOptions {
                endpoint: "tcp://127.0.0.1:1".into(),
                token: "token".into(),
                scrollback: 100,
                started: chrono::Utc::now(),
                node: NodeInfo::new("test"),
                tailscale_auth: false,
                resize_policy: ResizePolicy::ActiveClient,
                idle_timeout: Duration::from_millis(30_000),
            },
            crate::journal::EventJournalOptions::default(),
        ));
        let (outgoing, mut incoming) = mpsc::channel(8192);
        subscribe_events(
            state.clone(),
            EventSubscriptionSpec {
                session: None,
                pane: None,
                window: None,
                all: true,
                kinds: Vec::new(),
                since_seq: None,
                event_batch_zstd: false,
            },
            outgoing,
        )
        .unwrap();
        for _ in 0..2_000 {
            state.event_for("test_event", None, None, None, serde_json::Value::Null);
        }
        let mut payloads = Vec::new();
        while let Ok(Some(frame)) =
            tokio::time::timeout(Duration::from_millis(300), incoming.recv()).await
        {
            payloads.push(frame.payload);
        }
        let distinct: std::collections::HashSet<_> = payloads.iter().cloned().collect();
        assert!(!payloads.is_empty());
        assert_eq!(payloads.len(), distinct.len());
    }

    #[test]
    fn tombstone_reclamation_evicts_oldest_entries() {
        let mut inner = Inner {
            sessions: HashMap::new(),
            session_target_index: SessionTargetIndex::default(),
            panes: HashMap::new(),
            pane_stream_index: HashMap::new(),
            pane_target_index: PaneTargetIndex::default(),
            tombstones: HashMap::new(),
            tombstone_target_index: TombstoneTargetIndex::default(),
            next_tombstone: 0,
        };
        for index in 0..1_280 {
            inner.insert_tombstone(format!("pane:{index}"), "pane".into(), Some(0), None);
        }
        assert_eq!(inner.tombstones.len(), 1024);
        assert!(!inner.tombstones.contains_key("pane:255"));
        assert!(inner.tombstones.contains_key("pane:256"));
        assert!(inner.tombstones.contains_key("pane:1279"));
        let indexed_ids: std::collections::HashSet<_> =
            inner.tombstone_target_index.values().flatten().collect();
        for id in inner.tombstones.keys() {
            assert!(indexed_ids.contains(id));
        }
        assert!(
            inner
                .tombstone_target_index
                .values()
                .flatten()
                .all(|id| inner.tombstones.contains_key(id))
        );
    }

    #[test]
    fn repetitive_output_frames_compress_past_one_hundred_x() {
        let payload = b"hyperlattice worker output line\n".repeat(2_048);
        let frame = compressed_output_seq_frame(
            &PaneId::new(),
            0,
            &payload,
            OutputCompression::Zstd,
            false,
        )
        .expect("frame compresses");
        let (_, _, compressed) =
            crate::wire::decode_output_seq(&frame.payload).expect("output frame");
        assert!(
            compressed.len() * 100 < payload.len(),
            "compressed to {} of {} bytes",
            compressed.len(),
            payload.len()
        );
        let decoded =
            crate::wire::decode_zstd_frame(&compressed, crate::wire::MAX_OUTPUT_ZSTD_BYTES)
                .expect("compressed output decodes");
        assert_eq!(decoded, payload);
        let compressed_vec = compress_capture_zstd(&payload).expect("capture compresses");
        assert!(
            compressed_vec.capacity() * 100 < payload.len(),
            "compressed allocation keeps {} bytes of capacity for {} input bytes",
            compressed_vec.capacity(),
            payload.len()
        );
    }

    #[test]
    fn tailscale_mesh_ips_match_only_cgnat_range() {
        assert!(tailscale_mesh_ip(&"100.64.0.2".parse().unwrap()));
        assert!(tailscale_mesh_ip(&"100.127.255.254".parse().unwrap()));
        assert!(!tailscale_mesh_ip(&"100.63.255.255".parse().unwrap()));
        assert!(!tailscale_mesh_ip(&"100.128.0.1".parse().unwrap()));
        assert!(!tailscale_mesh_ip(&"127.0.0.1".parse().unwrap()));
        assert!(tailscale_mesh_ip(&"::ffff:100.64.0.2".parse().unwrap()));
        assert!(!tailscale_mesh_ip(&"::ffff:100.128.0.1".parse().unwrap()));
        assert!(tailscale_mesh_ip(&"fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(!tailscale_mesh_ip(&"fd7a:115c:a1e1::1".parse().unwrap()));
    }

    #[test]
    fn tailscale_whois_prefers_login_name() {
        let sample = br#"{
            "Node": {"Name": "workbox.tailnet.ts.net."},
            "UserProfile": {"LoginName": "builder@example.com"}
        }"#;
        assert_eq!(
            parse_tailscale_whois(sample).as_deref(),
            Some("builder@example.com")
        );
        let node_only = br#"{"Node":{"Name":"workbox.tailnet.ts.net."}}"#;
        assert!(parse_tailscale_whois(node_only).is_none());
        assert!(parse_tailscale_whois(br"{}").is_none());
    }

    #[test]
    fn tailscale_admits_only_the_daemon_owner() {
        let status = br#"{
            "Self": {"UserID": 42},
            "User": {
                "42": {"LoginName": "owner@example.com"},
                "7": {"LoginName": "guest@example.com"}
            }
        }"#;
        let owner = parse_tailscale_owner(status).unwrap();
        assert_eq!(owner, "owner@example.com");
        assert!(tailscale_admits(&owner, "Owner@example.com"));
        assert!(!tailscale_admits(&owner, "guest@example.com"));
        assert!(!tailscale_admits(&owner, "tagged-devices"));
        assert!(parse_tailscale_owner(br#"{"Self":{"UserID":9},"User":{}}"#).is_none());
    }

    #[tokio::test]
    async fn tailscale_identity_cache_deduplicates_in_flight_lookups() {
        async fn resolve(calls: Arc<AtomicUsize>) -> Result<String> {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            Ok("builder@example.com".into())
        }

        let cache = Arc::new(TailscaleIdentityCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let ip = "100.64.0.2".parse().unwrap();
        let first = tokio::spawn({
            let cache = Arc::clone(&cache);
            let calls = Arc::clone(&calls);
            async move { cache.get_or_resolve(ip, resolve(calls)).await }
        });
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let mut rest = Vec::new();
        for _ in 0..7 {
            rest.push(tokio::spawn({
                let cache = Arc::clone(&cache);
                let calls = Arc::clone(&calls);
                async move { cache.get_or_resolve(ip, resolve(calls)).await }
            }));
        }
        assert_eq!(
            first.await.unwrap().unwrap().as_str(),
            "builder@example.com"
        );
        for task in rest {
            assert_eq!(task.await.unwrap().unwrap().as_str(), "builder@example.com");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn tailscale_identity_cache_reuses_negative_results_briefly() {
        let cache = TailscaleIdentityCache::default();
        let calls = AtomicUsize::new(0);
        let ip = "100.64.0.2".parse().unwrap();
        for _ in 0..2 {
            let result = cache
                .get_or_resolve(ip, async {
                    calls.fetch_add(1, Ordering::SeqCst);
                    bail!("no identity")
                })
                .await;
            assert!(result.is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

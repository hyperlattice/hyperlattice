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
use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerFile {
    pub pid: u32,
    pub endpoint: String,
    #[serde(default)]
    pub webhook_endpoint: Option<String>,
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
    run_server_with_webhook(root, scrollback, None).await
}

pub async fn run_server_with_webhook(
    root: PathBuf,
    scrollback: usize,
    webhook_listen: Option<&str>,
) -> Result<()> {
    std::fs::create_dir_all(&root)
        .with_context(|| format!("could not create {}", root.display()))?;
    if let Some(existing) = read_server_file(&root)
        && crate::client::MuxClient::connect(&existing.endpoint, &existing.token)
            .await
            .is_ok()
    {
        bail!(
            "mux server is already running for {}; stop it before starting another server",
            root.display()
        );
    }
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let webhook_listener = if let Some(address) = webhook_listen {
        Some(
            TcpListener::bind(address)
                .await
                .with_context(|| format!("could not bind webhook listener {address}"))?,
        )
    } else {
        None
    };
    let webhook_endpoint = webhook_listener
        .as_ref()
        .and_then(|listener| listener.local_addr().ok())
        .map(|address| format!("http://{address}"));
    let endpoint = format!("tcp://{}", listener.local_addr()?);
    let file = ServerFile {
        pid: std::process::id(),
        endpoint: endpoint.clone(),
        webhook_endpoint,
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
    ));
    let shutdown = Arc::clone(&state.shutdown);
    let accept_state = Arc::clone(&state);
    tokio::spawn(async move {
        shutdown.notified().await;
        accept_state.persist_automations();
        let _ = std::fs::remove_file(server_file(&root));
        drop(accept_state);
    });
    let scheduler_state = Arc::clone(&state);
    let scheduler_shutdown = Arc::clone(&state.shutdown);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => scheduler_state.run_scheduled_automations(),
                () = scheduler_shutdown.notified() => break,
            }
        }
    });
    let webhook_task = webhook_listener.map(|listener| {
        let state = Arc::clone(&state);
        tokio::spawn(run_webhook_listener(listener, state))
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
    if let Some(task) = webhook_task {
        task.abort();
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

const MAX_AUTOMATION_PROCESSES: usize = 16;
const MAX_AUTOMATION_CHAIN_DEPTH: u64 = 8;
const AUTOMATION_OUTPUT_LIMIT: usize = 16 * 1024;

fn automation_template_value(event: &Event, key: &str) -> Option<String> {
    match key {
        "at" => Some(event.at.to_rfc3339()),
        "event" | "kind" => Some(event.kind.clone()),
        "session" => Some(
            event
                .session
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
        ),
        "window" => Some(
            event
                .window
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
        ),
        "pane" => Some(
            event
                .pane
                .as_ref()
                .map_or_else(String::new, ToString::to_string),
        ),
        _ => key.strip_prefix("data.").and_then(|path| {
            let mut value = &event.data;
            for part in path.split('.') {
                if part.is_empty() {
                    return None;
                }
                value = value.get(part)?;
            }
            match value {
                serde_json::Value::String(text) => Some(text.clone()),
                serde_json::Value::Number(number) => Some(number.to_string()),
                serde_json::Value::Bool(boolean) => Some(boolean.to_string()),
                _ => None,
            }
        }),
    }
}

fn render_automation_template(template: &str, event: &Event) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            rendered.push_str(&rest[start..]);
            return rendered;
        };
        let key = after[..end].trim();
        let token_end = start + 2 + end + 2;
        if let Some(value) = automation_template_value(event, key) {
            rendered.push_str(&value);
        } else {
            rendered.push_str(&rest[start..token_end]);
        }
        rest = &rest[token_end..];
    }
    rendered.push_str(rest);
    rendered
}

enum AutomationWait {
    Exited(std::process::ExitStatus),
    TimedOut,
}

fn kill_automation_child(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Some(pid) = i32::try_from(child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
    let _ = child.kill();
}

fn wait_automation_child(
    child: &mut std::process::Child,
    timeout: Option<std::time::Duration>,
) -> std::io::Result<AutomationWait> {
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(AutomationWait::Exited(status));
        }
        if timeout.is_some_and(|timeout| started.elapsed() >= timeout) {
            kill_automation_child(child);
            let _ = child.wait();
            return Ok(AutomationWait::TimedOut);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[derive(Default)]
struct AutomationOutputCapture {
    stdout: Arc<Mutex<Vec<u8>>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    truncated: Arc<AtomicBool>,
    active: Arc<AtomicUsize>,
}

impl AutomationOutputCapture {
    fn capture_pipe(&self, mut reader: impl std::io::Read + Send + 'static, stderr: bool) {
        self.active.fetch_add(1, Ordering::Relaxed);
        let buffer = Arc::clone(if stderr { &self.stderr } else { &self.stdout });
        let truncated = Arc::clone(&self.truncated);
        let active = Arc::clone(&self.active);
        std::thread::spawn(move || {
            let mut chunk = [0; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let mut buffer = buffer.lock().unwrap();
                        buffer.extend_from_slice(&chunk[..read]);
                        if buffer.len() > AUTOMATION_OUTPUT_LIMIT {
                            let excess = buffer.len() - AUTOMATION_OUTPUT_LIMIT;
                            buffer.drain(..excess);
                            truncated.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
            active.fetch_sub(1, Ordering::Relaxed);
        });
    }

    fn finish(&self) -> (String, String, bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        while self.active.load(Ordering::Relaxed) != 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let stdout = self.stdout.lock().unwrap().clone();
        let stderr = self.stderr.lock().unwrap().clone();
        (
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
            self.truncated.load(Ordering::Relaxed),
        )
    }
}

struct AutomationInflightGuard(Arc<AtomicUsize>);

struct AutomationRunningGuard {
    running: Arc<Mutex<HashSet<String>>>,
    id: String,
}

impl Drop for AutomationRunningGuard {
    fn drop(&mut self) {
        self.running.lock().unwrap().remove(&self.id);
    }
}

impl Drop for AutomationInflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Inner {
    sessions: HashMap<SessionId, Session>,
    panes: HashMap<PaneId, Arc<PaneHandle>>,
    tombstones: HashMap<String, (String, Option<i32>)>,
}

pub struct ServerState {
    root: PathBuf,
    inner: RwLock<Inner>,
    automations: Arc<RwLock<HashMap<String, crate::wire::AutomationInfo>>>,
    automation_schedule: Mutex<HashMap<String, std::time::Instant>>,
    automation_cooldowns: Mutex<HashMap<String, std::time::Instant>>,
    automation_inflight: Arc<AtomicUsize>,
    automation_running: Arc<Mutex<HashSet<String>>>,
    events: broadcast::Sender<Event>,
    shutdown: Arc<Notify>,
    endpoint: String,
    token: String,
    scrollback: usize,
    started: chrono::DateTime<chrono::Utc>,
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

impl ServerState {
    fn new(
        root: PathBuf,
        endpoint: String,
        token: String,
        scrollback: usize,
        started: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let (events, _) = broadcast::channel(1024);
        let automations = load_automations(&root);
        let now = std::time::Instant::now();
        let automation_schedule = automations
            .values()
            .filter_map(|automation| {
                automation.every_secs.map(|seconds| {
                    (
                        automation.id.clone(),
                        now + std::time::Duration::from_secs(seconds),
                    )
                })
            })
            .collect();
        Self {
            root,
            inner: RwLock::new(Inner {
                sessions: HashMap::new(),
                panes: HashMap::new(),
                tombstones: HashMap::new(),
            }),
            automations: Arc::new(RwLock::new(automations)),
            automation_schedule: Mutex::new(automation_schedule),
            automation_cooldowns: Mutex::new(HashMap::new()),
            automation_inflight: Arc::new(AtomicUsize::new(0)),
            automation_running: Arc::new(Mutex::new(HashSet::new())),
            events,
            shutdown: Arc::new(Notify::new()),
            endpoint,
            token,
            scrollback,
            started,
        }
    }

    fn event_for(
        self: &Arc<Self>,
        kind: &str,
        session: Option<&SessionId>,
        window: Option<&WindowId>,
        pane: Option<&PaneId>,
        data: serde_json::Value,
    ) -> Event {
        let mut event = Event::new(kind);
        event.session = session.cloned();
        event.window = window.cloned();
        event.pane = pane.cloned();
        event.data = data;
        let _ = self.events.send(event.clone());
        self.run_automations(&event);
        event
    }

    fn persist_automations(&self) {
        let mut automations: Vec<_> = self.automations.read().unwrap().values().cloned().collect();
        for automation in &mut automations {
            automation.last_stdout.clear();
            automation.last_stderr.clear();
            automation.last_output_truncated = false;
        }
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

    fn run_automations(self: &Arc<Self>, event: &Event) {
        let matches: Vec<crate::wire::AutomationInfo> = self
            .automations
            .read()
            .unwrap()
            .values()
            .filter(|automation| {
                let completion = matches!(
                    event.kind.as_str(),
                    "automation_completed" | "automation_failed"
                );
                let chain_depth = event
                    .data
                    .get("automation_chain_depth")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let self_completion = completion
                    && event
                        .data
                        .get("automation_id")
                        .and_then(serde_json::Value::as_str)
                        == Some(automation.id.as_str());
                !(self_completion || (completion && chain_depth >= MAX_AUTOMATION_CHAIN_DEPTH))
                    && event_pattern_matches(&automation.event, &event.kind)
                    && event_payload_matches(&automation.event_match, &event.data)
                    && automation.session.as_ref().is_none_or(|filter| {
                        self.automation_session_matches(filter, event.session.as_ref())
                    })
            })
            .cloned()
            .collect();
        for automation in matches {
            self.start_automation(automation, event);
        }
    }

    fn run_scheduled_automations(self: &Arc<Self>) {
        let now = std::time::Instant::now();
        let due: Vec<crate::wire::AutomationInfo> = {
            let automations = self.automations.read().unwrap();
            let mut schedules = self.automation_schedule.lock().unwrap();
            automations
                .values()
                .filter_map(|automation| {
                    let Some(seconds) = automation.every_secs else {
                        schedules.remove(&automation.id);
                        return None;
                    };
                    let interval = std::time::Duration::from_secs(seconds);
                    let next = schedules
                        .entry(automation.id.clone())
                        .or_insert(now + interval);
                    if now < *next {
                        return None;
                    }
                    *next = now + interval;
                    Some(automation.clone())
                })
                .collect()
        };
        for automation in due {
            let mut event = Event::new("automation_scheduled");
            event.data = serde_json::json!({
                "automation_id": automation.id,
                "automation_name": automation.name,
            });
            self.start_automation(automation, &event);
        }
    }

    fn start_automation(
        self: &Arc<Self>,
        mut automation: crate::wire::AutomationInfo,
        event: &Event,
    ) {
        let inflight = Arc::clone(&self.automation_inflight);
        if inflight.fetch_add(1, Ordering::Relaxed) >= MAX_AUTOMATION_PROCESSES {
            inflight.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        let running_guard = if automation.no_overlap {
            let mut running = self.automation_running.lock().unwrap();
            if !running.insert(automation.id.clone()) {
                inflight.fetch_sub(1, Ordering::Relaxed);
                return;
            }
            Some(AutomationRunningGuard {
                running: Arc::clone(&self.automation_running),
                id: automation.id.clone(),
            })
        } else {
            None
        };
        if let Some(seconds) = automation.cooldown_secs {
            let cooldown = std::time::Duration::from_secs(seconds);
            let now = std::time::Instant::now();
            let mut cooldowns = self.automation_cooldowns.lock().unwrap();
            if cooldowns
                .get(&automation.id)
                .is_some_and(|last| now.duration_since(*last) < cooldown)
            {
                inflight.fetch_sub(1, Ordering::Relaxed);
                return;
            }
            cooldowns.insert(automation.id.clone(), now);
        }
        let mut removed_once = false;
        {
            let mut stored_automations = self.automations.write().unwrap();
            if automation.once {
                stored_automations.remove(&automation.id);
                removed_once = true;
            } else if let Some(stored) = stored_automations.get_mut(&automation.id) {
                stored.runs += 1;
                automation.runs = stored.runs;
                stored.last_stdout.clear();
                stored.last_stderr.clear();
                stored.last_output_truncated = false;
            }
        }
        if removed_once {
            self.automation_schedule
                .lock()
                .unwrap()
                .remove(&automation.id);
            self.persist_automations();
        }
        let guard = AutomationInflightGuard(inflight);
        let automation_id = automation.id.clone();
        let automations = Arc::clone(&self.automations);
        let event = event.clone();
        let event_json = serde_json::to_string(&event).unwrap_or_default();
        let event_kind = event.kind.clone();
        let event_session = event.session.as_ref().map(ToString::to_string);
        let event_window = event.window.as_ref().map(ToString::to_string);
        let event_pane = event.pane.as_ref().map(ToString::to_string);
        let timeout = automation.timeout_secs.map(std::time::Duration::from_secs);
        let retry_delay = automation
            .retry_delay_secs
            .map(std::time::Duration::from_secs);
        let state = Arc::clone(self);
        std::thread::spawn(move || {
            let _guard = guard;
            let _running_guard = running_guard;
            let rendered_command: Vec<String> = automation
                .command
                .iter()
                .map(|argument| render_automation_template(argument, &event))
                .collect();
            let Some((program, args)) = rendered_command.split_first() else {
                return;
            };
            let mut command = std::process::Command::new(program);
            command.args(args);
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt as _;
                command.process_group(0);
            }
            if let Some(cwd) = &automation.cwd {
                command.current_dir(render_automation_template(cwd, &event));
            }
            for assignment in &automation.env {
                if let Some((name, value)) = assignment.split_once('=') {
                    command.env(name, render_automation_template(value, &event));
                }
            }
            if automation.capture_output {
                command.stdout(std::process::Stdio::piped());
                command.stderr(std::process::Stdio::piped());
            }
            let output_capture = automation
                .capture_output
                .then(AutomationOutputCapture::default);
            let mut event_file = tempfile::NamedTempFile::new().ok();
            if let Some(file) = event_file.as_mut()
                && (file.write_all(event_json.as_bytes()).is_err() || file.flush().is_err())
            {
                event_file = None;
            }
            if let Some(file) = &event_file {
                command.env("HL_MUX_EVENT_FILE", file.path());
            }
            if event_json.len() <= 100_000 {
                command.env("HL_MUX_EVENT_JSON", &event_json);
            }
            command.env("HL_MUX_EVENT_KIND", event_kind);
            command.env("HL_MUX_AUTOMATION_ID", &automation_id);
            if let Some(session) = event_session {
                command.env("HL_MUX_SESSION", session);
            }
            if let Some(window) = event_window {
                command.env("HL_MUX_WINDOW", window);
            }
            if let Some(pane) = event_pane {
                command.env("HL_MUX_PANE", pane);
            }
            let started = std::time::Instant::now();
            let mut attempts = 0;
            let result = loop {
                attempts += 1;
                let result = match command.spawn() {
                    Ok(mut child) => {
                        if let Some(capture) = &output_capture {
                            if let Some(stdout) = child.stdout.take() {
                                capture.capture_pipe(stdout, false);
                            }
                            if let Some(stderr) = child.stderr.take() {
                                capture.capture_pipe(stderr, true);
                            }
                        }
                        wait_automation_child(&mut child, timeout)
                    }
                    Err(error) => Err(error),
                };
                let failed = match &result {
                    Ok(AutomationWait::Exited(status)) => !status.success(),
                    Ok(AutomationWait::TimedOut) | Err(_) => true,
                };
                if !failed || attempts > automation.retries {
                    break result;
                }
                if let Some(delay) = retry_delay {
                    std::thread::sleep(delay);
                }
            };
            let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            let (outcome, exit_status, error) = match &result {
                Ok(AutomationWait::Exited(status)) if status.success() => {
                    ("success", status.code(), None)
                }
                Ok(AutomationWait::Exited(status)) => ("failure", status.code(), None),
                Ok(AutomationWait::TimedOut) => (
                    "timeout",
                    None,
                    automation
                        .timeout_secs
                        .map(|seconds| format!("timed out after {seconds}s")),
                ),
                Err(error) => ("error", None, Some(error.to_string())),
            };
            {
                if let Some(stored) = automations.write().unwrap().get_mut(&automation_id) {
                    stored.last_attempts = attempts;
                    stored.last_duration_ms = Some(duration_ms);
                    if let Some(capture) = &output_capture {
                        let (stdout, stderr, truncated) = capture.finish();
                        stored.last_stdout = stdout;
                        stored.last_stderr = stderr;
                        stored.last_output_truncated = truncated;
                    }
                    stored.last_exit_status = exit_status;
                    stored.last_error = error.clone();
                    if outcome == "success" {
                        stored.success_count += 1;
                    } else {
                        stored.failure_count += 1;
                    }
                }
            }
            let chain_depth = event
                .data
                .get("automation_chain_depth")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
                + 1;
            let kind = if outcome == "success" {
                "automation_completed"
            } else {
                "automation_failed"
            };
            state.event_for(
                kind,
                event.session.as_ref(),
                event.window.as_ref(),
                event.pane.as_ref(),
                serde_json::json!({
                    "automation_id": automation_id,
                    "automation_name": automation.name,
                    "outcome": outcome,
                    "duration_ms": duration_ms,
                    "attempts": attempts,
                    "exit_status": exit_status,
                    "error": error,
                    "automation_chain_depth": chain_depth,
                }),
            );
        });
    }

    fn status(&self) -> ServerStatus {
        let inner = self.inner.read().unwrap();
        ServerStatus {
            version: env!("CARGO_PKG_VERSION").into(),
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
        Request::EmitEvent {
            kind,
            session,
            pane,
            data,
        } => emit_custom_event(&state, &kind, session, pane, data).map(Response::Event),
        Request::AutomationAdd {
            name,
            event,
            event_match,
            session,
            once,
            no_overlap,
            every_secs,
            timeout_secs,
            retries,
            retry_delay_secs,
            capture_output,
            cooldown_secs,
            cwd,
            env,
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
            if every_secs == Some(0) {
                bail!("automation interval must be positive");
            }
            if timeout_secs == Some(0) {
                bail!("automation timeout must be positive");
            }
            if cooldown_secs == Some(0) {
                bail!("automation cooldown must be positive");
            }
            if cwd.as_deref().is_some_and(str::is_empty) {
                bail!("automation working directory cannot be empty");
            }
            for rule in &event_match {
                let Some((key, _)) = rule.split_once('=') else {
                    bail!("automation event match must be KEY=VALUE: {rule}");
                };
                if key.is_empty() {
                    bail!("automation event match key cannot be empty");
                }
            }
            for assignment in &env {
                let Some((name, _)) = assignment.split_once('=') else {
                    bail!("automation environment assignment must be NAME=VALUE: {assignment}");
                };
                if name.is_empty() {
                    bail!("automation environment name cannot be empty");
                }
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
                event_match,
                session,
                once,
                no_overlap,
                every_secs,
                timeout_secs,
                retries,
                retry_delay_secs,
                capture_output,
                cooldown_secs,
                cwd,
                env,
                command,
                runs: 0,
                success_count: 0,
                failure_count: 0,
                last_duration_ms: None,
                last_attempts: 0,
                last_exit_status: None,
                last_error: None,
                last_stdout: String::new(),
                last_stderr: String::new(),
                last_output_truncated: false,
            };
            if let Some(seconds) = every_secs {
                state.automation_schedule.lock().unwrap().insert(
                    info.id.clone(),
                    std::time::Instant::now() + std::time::Duration::from_secs(seconds),
                );
            }
            state
                .automations
                .write()
                .unwrap()
                .insert(info.id.clone(), info.clone());
            state.persist_automations();
            Ok(Response::Automation(info))
        }
        Request::AutomationList => Ok(Response::Automations(list_automations(&state))),
        Request::AutomationTrigger { targets } => {
            trigger_automations(&state, targets).map(|_| Response::Done)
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
                        state
                            .automation_schedule
                            .lock()
                            .unwrap()
                            .remove(&matches[0]);
                        state
                            .automation_cooldowns
                            .lock()
                            .unwrap()
                            .remove(&matches[0]);
                    }
                    _ => bail!("automation target is ambiguous: {target}"),
                }
            }
            drop(automations);
            state.persist_automations();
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
        session: session.clone(),
        label: RwLock::new(spawn.label.clone()),
        cwd: spawn.cwd.clone(),
        argv: spawn.argv.clone(),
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

fn compacted_ascii_startswith(value: &str, prefix: &str) -> bool {
    let mut value = value.bytes().filter(|byte| *byte != b'-');
    prefix.bytes().all(|byte| value.next() == Some(byte))
}

fn matches_id(id: &str, target: &str) -> bool {
    id == target
        || id.ends_with(target)
        || id
            .split_once(':')
            .is_some_and(|(_, suffix)| compacted_ascii_startswith(suffix, target))
}

fn event_payload_matches(rules: &[String], data: &serde_json::Value) -> bool {
    rules.iter().all(|rule| {
        let Some((path, expected)) = rule.split_once('=') else {
            return false;
        };
        event_payload_value(data, path).is_some_and(|value| match value {
            serde_json::Value::String(actual) => actual == expected,
            serde_json::Value::Bool(actual) => actual.to_string() == expected,
            serde_json::Value::Number(actual) => actual.to_string() == expected,
            serde_json::Value::Null => expected == "null",
            _ => false,
        })
    })
}

fn event_payload_value<'a>(
    mut value: &'a serde_json::Value,
    path: &str,
) -> Option<&'a serde_json::Value> {
    for part in path.split('.') {
        value = value.get(part)?;
    }
    Some(value)
}

fn event_pattern_matches(pattern: &str, kind: &str) -> bool {
    let pattern = pattern.as_bytes();
    let kind = kind.as_bytes();
    let (mut pattern_index, mut kind_index) = (0, 0);
    let mut star = None;
    let mut star_kind_index = 0;
    while kind_index < kind.len() {
        if pattern_index < pattern.len() && pattern[pattern_index] == kind[kind_index] {
            pattern_index += 1;
            kind_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star = Some(pattern_index);
            pattern_index += 1;
            star_kind_index = kind_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            star_kind_index += 1;
            kind_index = star_kind_index;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

const WEBHOOK_MAX_HEAD_BYTES: usize = 64 * 1024;
const WEBHOOK_MAX_BODY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Deserialize)]
struct WebhookEventRequest {
    kind: String,
    session: Option<String>,
    pane: Option<String>,
    #[serde(default)]
    data: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct WebhookAutomationTriggerRequest {
    targets: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WebhookEventBatchRequest {
    events: Vec<WebhookEventRequest>,
}

fn list_automations(state: &Arc<ServerState>) -> Vec<crate::wire::AutomationInfo> {
    let mut automations: Vec<_> = state
        .automations
        .read()
        .unwrap()
        .values()
        .cloned()
        .collect();
    automations.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    automations
}

fn trigger_automations(state: &Arc<ServerState>, targets: Vec<String>) -> Result<usize> {
    if targets.is_empty() {
        bail!("pass at least one automation id or name");
    }
    let automations = state.automations.read().unwrap();
    let mut selected = Vec::new();
    for target in targets {
        let matches: Vec<_> = automations
            .values()
            .filter(|automation| {
                automation.id == target
                    || automation.name == target
                    || automation.id.ends_with(&target)
            })
            .cloned()
            .collect();
        match matches.len() {
            0 => bail!("automation not found: {target}"),
            1 => selected.push(matches[0].clone()),
            _ => bail!("automation target is ambiguous: {target}"),
        }
    }
    drop(automations);
    let count = selected.len();
    for automation in selected {
        let mut event = Event::new("automation_triggered");
        event.data = serde_json::json!({
            "automation_id": automation.id,
            "automation_name": automation.name,
        });
        state.start_automation(automation, &event);
    }
    Ok(count)
}

fn emit_custom_event(
    state: &Arc<ServerState>,
    kind: &str,
    session: Option<String>,
    pane: Option<String>,
    data: serde_json::Value,
) -> Result<Event> {
    if !valid_custom_event_kind(kind) {
        bail!(
            "custom event kinds must use the custom. namespace and contain only letters, numbers, dots, dashes, and underscores"
        );
    }
    let pane_handle = pane
        .as_deref()
        .map(|target| resolve_pane(state, Some(target), session.as_deref()))
        .transpose()?;
    let (session_id, pane_id) = if let Some(pane_handle) = pane_handle {
        (
            Some(pane_handle.session.clone()),
            Some(pane_handle.id.clone()),
        )
    } else {
        (
            session
                .as_deref()
                .map(|target| resolve_session(state, Some(target)))
                .transpose()?,
            None,
        )
    };
    Ok(state.event_for(kind, session_id.as_ref(), None, pane_id.as_ref(), data))
}

async fn run_webhook_listener(listener: TcpListener, state: Arc<ServerState>) {
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    if let Err(error) = handle_webhook_connection(stream, state).await {
                        tracingless_eprintln(format_args!("mux webhook error: {error}\n"));
                    }
                });
            }
            () = state.shutdown.notified() => break,
        }
    }
}

struct WebhookRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_webhook_request(stream: &mut TcpStream) -> Result<Option<WebhookRequest>> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut scan_from = 0usize;
    let header_end = loop {
        if bytes.len() >= 4
            && let Some(position) = bytes[scan_from..]
                .windows(4)
                .position(|window| window == b"\r\n\r\n")
        {
            break scan_from + position + 4;
        }
        scan_from = bytes.len().saturating_sub(3);
        if bytes.len() > WEBHOOK_MAX_HEAD_BYTES {
            bail!("webhook request headers are too large");
        }
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            if bytes.is_empty() {
                return Ok(None);
            }
            bail!("webhook request ended before headers completed");
        }
        bytes.extend_from_slice(&chunk[..read]);
    };
    let head = std::str::from_utf8(&bytes[..header_end])
        .map_err(|_| eyre!("webhook request headers must be UTF-8"))?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(path), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        bail!("invalid webhook request line");
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        bail!("unsupported webhook HTTP version");
    }
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            bail!("invalid webhook header");
        };
        headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
    }
    if headers.contains_key("transfer-encoding") {
        bail!("chunked webhook requests are not supported");
    }
    let content_length = match headers.get("content-length") {
        Some(value) => value.parse::<usize>()?,
        None => 0,
    };
    if content_length > WEBHOOK_MAX_BODY_BYTES {
        bail!("webhook request body is too large");
    }
    let method = method.to_owned();
    let path = path.to_owned();
    let mut body = bytes.split_off(header_end);
    while body.len() < content_length {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            bail!("webhook request ended before body completed");
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    Ok(Some(WebhookRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn webhook_authorized(request: &WebhookRequest, token: &str) -> bool {
    request
        .headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|value| value == token)
        || request
            .headers
            .get("x-hyperlattice-token")
            .is_some_and(|value| value == token)
}

async fn write_webhook_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: serde_json::Value,
) -> Result<()> {
    let body = serde_json::to_vec(&body)?;
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.flush().await?;
    Ok(())
}

async fn answer_webhook_request(
    request: WebhookRequest,
    state: &Arc<ServerState>,
) -> (u16, &'static str, serde_json::Value) {
    if !webhook_authorized(&request, &state.token) {
        return (
            401,
            "Unauthorized",
            serde_json::json!({"error": "missing or invalid bearer token"}),
        );
    }
    if request.method == "GET" && request.path == "/health" {
        return (200, "OK", serde_json::json!({"ok": true}));
    }
    if request.method == "GET" && request.path == "/automations" {
        return (
            200,
            "OK",
            serde_json::json!({"automations": list_automations(state)}),
        );
    }
    if request.method == "POST" && request.path == "/automations/trigger" {
        let trigger_request: WebhookAutomationTriggerRequest =
            match serde_json::from_slice(&request.body) {
                Ok(request) => request,
                Err(error) => {
                    return (
                        400,
                        "Bad Request",
                        serde_json::json!({"error": format!("invalid trigger JSON: {error}")}),
                    );
                }
            };
        return match trigger_automations(state, trigger_request.targets) {
            Ok(triggered) => (200, "OK", serde_json::json!({"triggered": triggered})),
            Err(error) => (
                400,
                "Bad Request",
                serde_json::json!({"error": error.to_string()}),
            ),
        };
    }
    if request.method == "POST" && request.path == "/events/batch" {
        let batch_request: WebhookEventBatchRequest = match serde_json::from_slice(&request.body) {
            Ok(request) => request,
            Err(error) => {
                return (
                    400,
                    "Bad Request",
                    serde_json::json!({"error": format!("invalid event batch JSON: {error}")}),
                );
            }
        };
        if batch_request.events.is_empty() {
            return (
                400,
                "Bad Request",
                serde_json::json!({"error": "event batch cannot be empty"}),
            );
        }
        if batch_request.events.len() > 100 {
            return (
                400,
                "Bad Request",
                serde_json::json!({"error": "event batches are limited to 100 events"}),
            );
        }
        let results: Vec<_> = batch_request
            .events
            .into_iter()
            .enumerate()
            .map(|(index, event_request)| {
                match emit_custom_event(
                    state,
                    &event_request.kind,
                    event_request.session,
                    event_request.pane,
                    event_request.data,
                ) {
                    Ok(event) => serde_json::json!({"index": index, "ok": true, "event": event}),
                    Err(error) => serde_json::json!({
                        "index": index,
                        "ok": false,
                        "error": error.to_string(),
                    }),
                }
            })
            .collect();
        return (200, "OK", serde_json::json!({"results": results}));
    }
    if request.method == "POST" && request.path == "/events" {
        let event_request: WebhookEventRequest = match serde_json::from_slice(&request.body) {
            Ok(request) => request,
            Err(error) => {
                return (
                    400,
                    "Bad Request",
                    serde_json::json!({"error": format!("invalid event JSON: {error}")}),
                );
            }
        };
        return match emit_custom_event(
            state,
            &event_request.kind,
            event_request.session,
            event_request.pane,
            event_request.data,
        ) {
            Ok(event) => (200, "OK", serde_json::json!({"event": event})),
            Err(error) => (
                400,
                "Bad Request",
                serde_json::json!({"error": error.to_string()}),
            ),
        };
    }
    (
        404,
        "Not Found",
        serde_json::json!({"error": "unsupported webhook endpoint"}),
    )
}

#[derive(Default)]
struct EventStreamFilter {
    kinds: Vec<String>,
    sessions: Vec<String>,
    windows: Vec<String>,
    panes: Vec<String>,
}

impl EventStreamFilter {
    fn matches(&self, event: &Event) -> bool {
        (self.kinds.is_empty()
            || self
                .kinds
                .iter()
                .any(|pattern| event_pattern_matches(pattern, &event.kind)))
            && (self.sessions.is_empty()
                || event.session.as_ref().is_some_and(|id| {
                    self.sessions
                        .iter()
                        .any(|target| matches_id(id.as_str(), target))
                }))
            && (self.windows.is_empty()
                || event.window.as_ref().is_some_and(|id| {
                    self.windows
                        .iter()
                        .any(|target| matches_id(id.as_str(), target))
                }))
            && (self.panes.is_empty()
                || event.pane.as_ref().is_some_and(|id| {
                    self.panes
                        .iter()
                        .any(|target| matches_id(id.as_str(), target))
                }))
    }
}

fn is_event_stream_path(path: &str) -> bool {
    path == "/events/stream" || path.starts_with("/events/stream?")
}

fn event_stream_filter(path: &str) -> Result<EventStreamFilter> {
    let mut filter = EventStreamFilter::default();
    let Some((_, query)) = path.split_once('?') else {
        return Ok(filter);
    };
    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
        if value.is_empty() {
            bail!("event stream filter values cannot be empty");
        }
        match key.as_ref() {
            "kind" => filter.kinds.push(value.into_owned()),
            "session" => filter.sessions.push(value.into_owned()),
            "window" => filter.windows.push(value.into_owned()),
            "pane" => filter.panes.push(value.into_owned()),
            _ => {}
        }
    }
    Ok(filter)
}

async fn write_sse(stream: &mut TcpStream, bytes: &[u8]) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(5), stream.write_all(bytes))
        .await
        .map_err(|_| eyre!("webhook event stream write timed out"))??;
    Ok(())
}

async fn stream_webhook_events(
    mut stream: TcpStream,
    state: Arc<ServerState>,
    filter: EventStreamFilter,
) -> Result<()> {
    let mut events = state.events.subscribe();
    write_sse(
        &mut stream,
        b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n: connected\n\n",
    )
    .await?;
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(15));
    let mut frame = Vec::with_capacity(256);
    loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        if !filter.matches(&event) {
                            continue;
                        }
                        frame.clear();
                        frame.extend_from_slice(b"event: ");
                        frame.extend_from_slice(event.kind.as_bytes());
                        frame.extend_from_slice(b"\ndata: ");
                        serde_json::to_writer(&mut frame, &event)?;
                        frame.extend_from_slice(b"\n\n");
                        write_sse(&mut stream, &frame).await?;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        write_sse(
                            &mut stream,
                            format!(": skipped {skipped} events\n\n").as_bytes(),
                        )
                        .await?;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = heartbeat.tick() => {
                write_sse(&mut stream, b": heartbeat\n\n").await?;
            }
            () = state.shutdown.notified() => break,
        }
    }
    Ok(())
}

async fn handle_webhook_connection(mut stream: TcpStream, state: Arc<ServerState>) -> Result<()> {
    let request = match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        read_webhook_request(&mut stream),
    )
    .await
    {
        Ok(Ok(Some(request))) => request,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(error)) => {
            write_webhook_response(
                &mut stream,
                400,
                "Bad Request",
                serde_json::json!({"error": error.to_string()}),
            )
            .await?;
            return Ok(());
        }
        Err(_) => {
            write_webhook_response(
                &mut stream,
                408,
                "Request Timeout",
                serde_json::json!({"error": "webhook request timed out"}),
            )
            .await?;
            return Ok(());
        }
    };
    if webhook_authorized(&request, &state.token)
        && request.method == "GET"
        && is_event_stream_path(&request.path)
    {
        let filter = match event_stream_filter(&request.path) {
            Ok(filter) => filter,
            Err(error) => {
                write_webhook_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    serde_json::json!({"error": error.to_string()}),
                )
                .await?;
                return Ok(());
            }
        };
        return stream_webhook_events(stream, state, filter).await;
    }
    let (status, reason, body) = answer_webhook_request(request, &state).await;
    write_webhook_response(&mut stream, status, reason, body).await
}

fn valid_custom_event_kind(kind: &str) -> bool {
    let Some(suffix) = kind.strip_prefix("custom.") else {
        return false;
    };
    !suffix.is_empty()
        && suffix.len() <= 128
        && suffix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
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

#[cfg(test)]
mod tests {
    use super::{event_pattern_matches, event_payload_matches};

    #[test]
    fn automation_event_patterns_support_wildcards() {
        assert!(event_pattern_matches("*", "pane_exited"));
        assert!(event_pattern_matches(
            "custom.deploy.*",
            "custom.deploy.finished"
        ));
        assert!(event_pattern_matches(
            "custom.*.finished",
            "custom.deploy.finished"
        ));
        assert!(event_pattern_matches("pane_exited", "pane_exited"));
        assert!(!event_pattern_matches(
            "custom.deploy.*",
            "custom.build.finished"
        ));
        assert!(!event_pattern_matches(
            "custom.deploy",
            "custom.deploy.finished"
        ));
    }

    #[test]
    fn automation_payload_matches_dot_paths_and_scalars() {
        let data = serde_json::json!({
            "deploy": {"environment": "production", "version": 42, "canary": true},
            "missing_null": null,
        });
        assert!(event_payload_matches(
            &[
                "deploy.environment=production".into(),
                "deploy.version=42".into(),
                "deploy.canary=true".into(),
                "missing_null=null".into(),
            ],
            &data
        ));
        assert!(!event_payload_matches(
            &["deploy.environment=staging".into()],
            &data
        ));
        assert!(!event_payload_matches(&["deploy.missing=x".into()], &data));
    }
}

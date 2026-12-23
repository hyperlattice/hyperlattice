use crate::client::MuxClient;
use crate::detect::{
    ManifestReport, ManifestSet, OVERRIDE_DIR_NAME, PaneDetection, snapshot_from_screen,
};
use crate::model::{
    Event, PaneActivity, PaneId, PaneInfo, PaneStatus, ProgramBlockedKind, ProgramState, SessionId,
    WindowId,
};
use crate::wire::{Frame, Request, Response};
use bytes::Bytes;
use clap::{Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::time::Instant;

pub const DEFAULT_START_TIMEOUT_MS: u64 = 30_000;
pub const MIN_START_TIMEOUT_MS: u64 = 3_001;
pub const MAX_START_TIMEOUT_MS: u64 = 300_000;
pub const PROMPT_STALL_TIMEOUT_MS: u64 = 5_000;
pub const REPORT_PANE_ENV: &str = "HL_MUX_PANE";
pub const DEFAULT_UNTIL: [AgentState; 3] =
    [AgentState::Idle, AgentState::Done, AgentState::Blocked];

const SUBMIT_ENTER_DELAY: Duration = Duration::from_millis(100);
const START_QUIET: Duration = Duration::from_millis(2_000);
const START_POLL: Duration = Duration::from_millis(250);
const START_SHELL_QUIET: Duration = Duration::from_millis(300);
const START_SHELL_QUIET_WAIT: Duration = Duration::from_millis(3_000);
const START_FAILURE_LINES: usize = 12;
const LAUNCH_FAILURES: [&str; 4] = [
    "is not recognized as",
    "command not found",
    "no such file or directory",
    ": not found",
];
pub const DEFAULT_READ_LINES: usize = 80;
pub const AGENT_STORE_FILE: &str = "agents.json";
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

pub const ERR_NOT_FOUND: &str = "agent_not_found";
pub const ERR_NAME_TAKEN: &str = "agent_name_taken";
pub const ERR_NAME_INVALID: &str = "agent_name_invalid";
pub const ERR_KIND_UNKNOWN: &str = "agent_kind_unknown";
pub const ERR_KEY_INVALID: &str = "agent_key_invalid";
pub const ERR_PANE_BUSY: &str = "agent_pane_busy";
pub const ERR_NOT_READY: &str = "agent_not_ready";
pub const ERR_BLOCKED: &str = "agent_blocked";
pub const ERR_PROMPT_STALLED: &str = "agent_prompt_stalled";
pub const ERR_EXITED: &str = "agent_exited";
pub const ERR_TIMEOUT: &str = "timeout";
pub const ERR_INVALID_REQUEST: &str = "invalid_request";
pub const ERR_PANE_NOT_FOUND: &str = "pane_not_found";

pub const SKILL_NAME: &str = "hyperlattice-mux";
pub const SKILL_FILE: &str = "SKILL.md";
pub const SKILL: &str = include_str!("../skill/SKILL.md");

const OUTPUT_WAIT_RECHECK: Duration = Duration::from_millis(1_000);
const OUTPUT_WAIT_COALESCE: Duration = Duration::from_millis(25);

fn coded(code: &str, message: impl std::fmt::Display) -> eyre::Report {
    eyre!("{code}: {message}")
}

pub struct AgentKind {
    pub kind: &'static str,
    pub executable: &'static str,
}

pub const AGENT_KINDS: &[AgentKind] = &[
    AgentKind {
        kind: "pi",
        executable: "pi",
    },
    AgentKind {
        kind: "claude",
        executable: "claude",
    },
    AgentKind {
        kind: "codex",
        executable: "codex",
    },
    AgentKind {
        kind: "gemini",
        executable: "gemini",
    },
    AgentKind {
        kind: "cursor",
        executable: "cursor-agent",
    },
    AgentKind {
        kind: "devin",
        executable: "devin",
    },
    AgentKind {
        kind: "opencode",
        executable: "opencode",
    },
    AgentKind {
        kind: "copilot",
        executable: "copilot",
    },
    AgentKind {
        kind: "amp",
        executable: "amp",
    },
    AgentKind {
        kind: "grok",
        executable: "grok",
    },
    AgentKind {
        kind: "droid",
        executable: "droid",
    },
    AgentKind {
        kind: "kiro",
        executable: "kiro-cli",
    },
    AgentKind {
        kind: "qwen",
        executable: "qwen",
    },
    AgentKind {
        kind: "cline",
        executable: "cline",
    },
    AgentKind {
        kind: "hermes",
        executable: "hermes",
    },
    AgentKind {
        kind: "kilo",
        executable: "kilo",
    },
];

pub fn agent_executable(kind: &str) -> Option<&'static str> {
    AGENT_KINDS
        .iter()
        .find(|entry| entry.kind == kind)
        .map(|entry| entry.executable)
}

fn require_executable(kind: &str) -> Result<&'static str> {
    agent_executable(kind).ok_or_else(|| {
        let known: Vec<_> = AGENT_KINDS.iter().map(|entry| entry.kind).collect();
        coded(
            ERR_KIND_UNKNOWN,
            format!("unknown agent kind {kind}; use one of {}", known.join(", ")),
        )
    })
}

pub fn valid_agent_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn require_valid_name(name: &str) -> Result<()> {
    if !valid_agent_name(name) {
        return Err(coded(
            ERR_NAME_INVALID,
            format!("agent name {name:?} must match [a-z][a-z0-9_-]{{0,31}}"),
        ));
    }
    Ok(())
}

pub fn start_timeout(timeout_ms: Option<u64>) -> Result<Duration> {
    let timeout_ms = timeout_ms.unwrap_or(DEFAULT_START_TIMEOUT_MS);
    if !(MIN_START_TIMEOUT_MS..=MAX_START_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(coded(
            ERR_INVALID_REQUEST,
            format!(
                "start timeout must be {MIN_START_TIMEOUT_MS}..={MAX_START_TIMEOUT_MS} ms, got {timeout_ms}"
            ),
        ));
    }
    Ok(Duration::from_millis(timeout_ms))
}

pub fn logical_key_bytes(key: &str) -> Option<Vec<u8>> {
    let mut chars = key.chars();
    if let (Some(ch), None) = (chars.next(), chars.next()) {
        return (!ch.is_control()).then(|| ch.to_string().into_bytes());
    }
    let lower = key.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("ctrl+") {
        return match rest.as_bytes() {
            [ch] if ch.is_ascii_lowercase() => Some(vec![ch - b'a' + 1]),
            b"space" => Some(vec![0]),
            _ => None,
        };
    }
    match lower.as_str() {
        "shift+tab" | "backtab" => Some(b"\x1b[Z".to_vec()),
        "insert" => Some(b"\x1b[2~".to_vec()),
        _ => crate::cli::key_bytes(&lower),
    }
}

pub fn keys_to_bytes(keys: &[String]) -> Result<Vec<u8>> {
    if keys.is_empty() {
        return Err(coded(ERR_KEY_INVALID, "pass at least one key"));
    }
    let mut bytes = Vec::new();
    for key in keys {
        bytes.extend(
            logical_key_bytes(key)
                .ok_or_else(|| coded(ERR_KEY_INVALID, format!("unknown key: {key}")))?,
        );
    }
    Ok(bytes)
}

fn quote_arg(arg: &str, windows: bool) -> String {
    let safe = !arg.is_empty()
        && arg.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'/' | b'.' | b'_' | b'-' | b'=' | b':' | b',' | b'+' | b'@'
                )
        });
    if safe {
        arg.to_owned()
    } else if windows {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

pub fn launch_failure(text: &str, executable: &str, command_line: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let echo = lines
        .iter()
        .rposition(|line| line.trim_end().ends_with(command_line))?;
    let executable = executable.to_lowercase();
    lines[echo + 1..]
        .iter()
        .find(|line| {
            let line = line.to_lowercase();
            line.contains(&executable) && LAUNCH_FAILURES.iter().any(|text| line.contains(text))
        })
        .map(|line| line.trim().to_owned())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ReadSource {
    Visible,
    #[default]
    Recent,
    RecentUnwrapped,
    Detection,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum ReadFormat {
    #[default]
    Text,
    Ansi,
}

pub(crate) fn read_screen(
    screen: &vt100::Screen,
    source: ReadSource,
    lines: Option<usize>,
    ansi: bool,
) -> String {
    let capture = |unwrap: bool, rows: usize| {
        if ansi {
            String::from_utf8_lossy(&crate::render::capture_vt_limited(
                screen,
                true,
                unwrap,
                Some(rows),
            ))
            .into_owned()
        } else {
            crate::render::capture_text_limited(screen, true, unwrap, Some(rows))
        }
    };
    let visible = usize::from(screen.size().0);
    let recent = lines.unwrap_or(DEFAULT_READ_LINES);
    match source {
        ReadSource::Detection => tail_lines(&snapshot_from_screen(screen), lines),
        ReadSource::Visible => tail_lines(&capture(false, visible), lines),
        ReadSource::Recent => tail_lines(&capture(false, recent + visible), Some(recent)),
        ReadSource::RecentUnwrapped => tail_lines(&capture(true, recent + visible), Some(recent)),
    }
}

fn tail_lines(text: &str, lines: Option<usize>) -> String {
    String::from_utf8_lossy(&last_text_lines(text.as_bytes(), lines)).into_owned()
}

pub fn start_command_line(executable: &str, args: &[String], windows: bool) -> String {
    let mut line = executable.to_owned();
    for arg in args {
        line.push(' ');
        line.push_str(&quote_arg(arg, windows));
    }
    line
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
    Unknown,
}

impl AgentState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Error => "error",
            Self::Unknown => "unknown",
        }
    }
}

pub fn activity_state(activity: PaneActivity) -> AgentState {
    match activity {
        PaneActivity::Idle => AgentState::Idle,
        PaneActivity::Running | PaneActivity::Working => AgentState::Working,
        PaneActivity::WaitingForApproval | PaneActivity::WaitingForInput => AgentState::Blocked,
        PaneActivity::Done => AgentState::Done,
        PaneActivity::Error => AgentState::Error,
        PaneActivity::Unknown | PaneActivity::Exited | PaneActivity::Closed => AgentState::Unknown,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Completion {
    last: Option<PaneActivity>,
    active: bool,
    unseen: bool,
    seen: bool,
    named: bool,
}

impl Completion {
    pub(crate) fn effective(&self, raw: PaneActivity) -> PaneActivity {
        match raw {
            PaneActivity::Idle if self.unseen => PaneActivity::Done,
            PaneActivity::Done if self.seen => PaneActivity::Idle,
            other => other,
        }
    }

    pub(crate) fn observe(&mut self, raw: PaneActivity, named: bool) -> PaneActivity {
        let entered = self.last != Some(raw);
        self.last = Some(raw);
        let newly_named = named && !self.named;
        self.named = named;
        match raw {
            PaneActivity::Working
            | PaneActivity::WaitingForApproval
            | PaneActivity::WaitingForInput => self.begin_work(),
            PaneActivity::Running => {
                if named && (entered || newly_named) {
                    self.begin_work();
                }
            }
            PaneActivity::Idle => {
                if self.active {
                    self.unseen = true;
                }
                self.active = false;
            }
            PaneActivity::Done => {
                if entered {
                    self.unseen = true;
                    self.seen = false;
                }
                self.active = false;
            }
            PaneActivity::Error
            | PaneActivity::Unknown
            | PaneActivity::Exited
            | PaneActivity::Closed => {
                self.active = false;
                self.unseen = false;
                self.seen = false;
            }
        }
        self.effective(raw)
    }

    fn begin_work(&mut self) {
        self.active = true;
        self.unseen = false;
        self.seen = false;
    }

    pub(crate) fn mark_seen(&mut self, reset: bool) {
        self.unseen = false;
        self.seen = true;
        if reset {
            self.active = false;
        }
    }

    pub(crate) fn revision(&self) -> u64 {
        u64::from(self.unseen) | u64::from(self.seen) << 1
    }
}

pub fn agent_state(pane: &PaneInfo) -> AgentState {
    if !matches!(pane.status, PaneStatus::Running) {
        return AgentState::Unknown;
    }
    activity_state(pane.activity)
}

pub fn agent_blocked_kind(pane: &PaneInfo) -> Option<ProgramBlockedKind> {
    if agent_state(pane) != AgentState::Blocked {
        return None;
    }
    pane.program_records
        .iter()
        .filter(|record| record.state == ProgramState::Blocked)
        .find_map(|record| record.kind)
        .or((pane.activity == PaneActivity::WaitingForApproval)
            .then_some(ProgramBlockedKind::Permission))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub pane: PaneId,
    pub session: SessionId,
    #[serde(default)]
    pub window: Option<WindowId>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub app: Option<String>,
    pub state: AgentState,
    #[serde(default)]
    pub blocked_kind: Option<ProgramBlockedKind>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub report_to: Option<PaneId>,
}

pub fn agent_info(pane: &PaneInfo, entry: Option<&AgentEntry>) -> AgentInfo {
    AgentInfo {
        pane: pane.id.clone(),
        session: pane.session.clone(),
        window: pane.window.clone(),
        name: entry.and_then(AgentEntry::visible_name).map(str::to_owned),
        kind: entry.and_then(|entry| entry.kind.clone()),
        app: pane
            .program_records
            .iter()
            .find_map(|record| record.app.clone()),
        state: agent_state(pane),
        blocked_kind: agent_blocked_kind(pane),
        cwd: pane.cwd.clone(),
        report_to: entry.and_then(|entry| entry.report_to.clone()),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AgentRequest {
    Start {
        name: String,
        kind: String,
        pane: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        timeout_ms: Option<u64>,
        #[serde(default)]
        report_to: Option<String>,
    },
    List,
    Get {
        target: String,
    },
    Rename {
        target: String,
        name: Option<String>,
    },
    Prompt {
        target: String,
        text: String,
        #[serde(default)]
        wait: bool,
        #[serde(default)]
        until: Vec<AgentState>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    SendKeys {
        target: String,
        keys: Vec<String>,
    },
    Wait {
        target: String,
        #[serde(default)]
        until: Vec<AgentState>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    Explain {
        target: String,
    },
    Manifests,
    ReloadManifests,
    Focus {
        target: String,
    },
    Read {
        target: String,
        #[serde(default)]
        source: ReadSource,
        #[serde(default)]
        lines: Option<usize>,
        #[serde(default)]
        ansi: bool,
    },
    PaneSendText {
        pane: String,
        text: String,
    },
    PaneRun {
        pane: String,
        command: String,
    },
    PaneWaitOutput {
        pane: String,
        text: String,
        #[serde(default)]
        lines: Option<usize>,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneReply {
    pub pane: PaneId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateSource {
    Reported,
    Screen,
    OutputTiming,
}

impl StateSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Screen => "screen",
            Self::OutputTiming => "output_timing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExplanation {
    pub agent: AgentInfo,
    pub source: StateSource,
    pub detection: PaneDetection,
}

impl AgentExplanation {
    pub fn render_text(&self, verbose: bool) -> String {
        let mut out = format!("pane: {}\n", self.agent.pane);
        if let Some(name) = &self.agent.name {
            out.push_str(&format!("name: {name}\n"));
        }
        out.push_str(&format!(
            "effective state: {} (from {})\n",
            self.agent.state.as_str(),
            self.source.as_str()
        ));
        out.push_str(&format!(
            "identified agent: {}\n",
            self.detection.agent.as_deref().unwrap_or("none")
        ));
        out.push_str(&format!(
            "held screen state: {}\n",
            self.detection.held.label()
        ));
        out.push_str("current screen:\n");
        for line in self.detection.explanation.render_text(verbose).lines() {
            out.push_str(&format!("  {line}\n"));
        }
        out
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum AgentResponse {
    Agent(AgentInfo),
    Agents(Vec<AgentInfo>),
    Explanation(Box<AgentExplanation>),
    Manifests(ManifestReport),
    Text(String),
    Pane(PaneReply),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentEntry {
    pub name: String,
    pub kind: Option<String>,
    pub report_to: Option<PaneId>,
    reporting: bool,
    reported: Option<AgentState>,
}

impl AgentEntry {
    fn named(name: String) -> Self {
        Self {
            name,
            kind: None,
            report_to: None,
            reporting: false,
            reported: None,
        }
    }

    pub fn visible_name(&self) -> Option<&str> {
        (!self.name.is_empty()).then_some(self.name.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredAgent {
    pane: PaneId,
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    report_to: Option<PaneId>,
}

#[derive(Default)]
pub struct AgentRegistry {
    entries: HashMap<PaneId, AgentEntry>,
}

impl AgentRegistry {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entry(&self, pane: &PaneId) -> Option<&AgentEntry> {
        self.entries.get(pane)
    }

    pub fn name(&self, pane: &PaneId) -> Option<String> {
        self.entries
            .get(pane)
            .and_then(AgentEntry::visible_name)
            .map(str::to_owned)
    }

    pub fn pane_for_name(&self, name: &str) -> Option<&PaneId> {
        if name.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .find(|(_, entry)| entry.name == name)
            .map(|(pane, _)| pane)
    }

    fn require_free_name(&self, name: &str, pane: &PaneId) -> Result<()> {
        match self.pane_for_name(name) {
            Some(owner) if owner != pane => Err(coded(
                ERR_NAME_TAKEN,
                format!("agent name {name} is used by {owner}"),
            )),
            _ => Ok(()),
        }
    }

    pub fn register(&mut self, pane: &PaneId, entry: AgentEntry) -> Result<()> {
        require_valid_name(&entry.name)?;
        self.require_free_name(&entry.name, pane)?;
        if let Some(existing) = self.entries.get(pane).and_then(AgentEntry::visible_name) {
            return Err(coded(
                ERR_PANE_BUSY,
                format!("pane {pane} already hosts agent {existing}"),
            ));
        }
        self.entries.insert(pane.clone(), entry);
        Ok(())
    }

    pub fn clear_name(&mut self, pane: &PaneId) -> Option<String> {
        let entry = self.entries.get_mut(pane)?;
        let previous = std::mem::take(&mut entry.name);
        if entry.report_to.is_none() {
            self.entries.remove(pane);
        }
        (!previous.is_empty()).then_some(previous)
    }

    fn restore(&mut self, pane: &PaneId, entry: AgentEntry) -> bool {
        let valid = entry.name.is_empty()
            || (valid_agent_name(&entry.name) && self.pane_for_name(&entry.name).is_none());
        if !valid || self.entries.contains_key(pane) {
            return false;
        }
        self.entries.insert(pane.clone(), entry);
        true
    }

    fn stored(&self) -> Vec<StoredAgent> {
        let mut stored: Vec<_> = self
            .entries
            .iter()
            .map(|(pane, entry)| StoredAgent {
                pane: pane.clone(),
                name: entry.name.clone(),
                kind: entry.kind.clone(),
                report_to: entry.report_to.clone(),
            })
            .collect();
        stored.sort_by(|left, right| left.pane.as_str().cmp(right.pane.as_str()));
        stored
    }

    pub fn rename(&mut self, pane: &PaneId, name: &str) -> Result<Option<String>> {
        require_valid_name(name)?;
        self.require_free_name(name, pane)?;
        match self.entries.get_mut(pane) {
            Some(entry) => {
                let previous = std::mem::replace(&mut entry.name, name.to_owned());
                Ok((!previous.is_empty()).then_some(previous))
            }
            None => {
                self.entries
                    .insert(pane.clone(), AgentEntry::named(name.to_owned()));
                Ok(None)
            }
        }
    }

    pub fn remove(&mut self, pane: &PaneId) -> Option<AgentEntry> {
        self.entries.remove(pane)
    }

    fn panes(&self) -> Vec<PaneId> {
        self.entries.keys().cloned().collect()
    }
}

pub fn override_dir(root: &Path) -> PathBuf {
    root.join(OVERRIDE_DIR_NAME)
}

pub struct AgentService {
    registry: Mutex<AgentRegistry>,
    submit: tokio::sync::Mutex<()>,
    override_dir: PathBuf,
    manifests: RwLock<Arc<ManifestSet>>,
    store: PathBuf,
    persisted: Mutex<Option<String>>,
    frozen: AtomicBool,
    output: tokio::sync::Notify,
    output_waiters: AtomicUsize,
}

struct OutputWaiter<'a>(&'a AgentService);

impl<'a> OutputWaiter<'a> {
    fn new(service: &'a AgentService) -> Self {
        service.output_waiters.fetch_add(1, Ordering::SeqCst);
        Self(service)
    }
}

impl Drop for OutputWaiter<'_> {
    fn drop(&mut self) {
        self.0.output_waiters.fetch_sub(1, Ordering::SeqCst);
    }
}

impl AgentService {
    pub fn new(root: &Path) -> Self {
        let override_dir = override_dir(root);
        Self {
            registry: Mutex::default(),
            submit: tokio::sync::Mutex::default(),
            manifests: RwLock::new(Arc::new(ManifestSet::with_overrides(&override_dir))),
            override_dir,
            store: root.join(AGENT_STORE_FILE),
            persisted: Mutex::default(),
            frozen: AtomicBool::new(false),
            output: tokio::sync::Notify::new(),
            output_waiters: AtomicUsize::new(0),
        }
    }

    pub(crate) fn note_output(&self) {
        if self.output_waiters.load(Ordering::SeqCst) > 0 {
            self.output.notify_waiters();
        }
    }

    pub(crate) fn freeze(&self) {
        self.frozen.store(true, Ordering::Relaxed);
    }

    fn persist(&self) {
        if self.frozen.load(Ordering::Relaxed) {
            return;
        }
        let stored = self.registry.lock().unwrap().stored();
        let Ok(text) = serde_json::to_string_pretty(&stored) else {
            return;
        };
        let mut persisted = self.persisted.lock().unwrap();
        if persisted.as_deref() == Some(text.as_str()) {
            return;
        }
        let tmp = self.store.with_extension("json.tmp");
        let written = std::fs::write(&tmp, &text).and_then(|()| std::fs::rename(&tmp, &self.store));
        if written.is_ok() {
            *persisted = Some(text);
        }
    }

    pub fn name(&self, pane: &PaneId) -> Option<String> {
        self.registry.lock().unwrap().name(pane)
    }

    pub fn manifests(&self) -> Arc<ManifestSet> {
        Arc::clone(&self.manifests.read().unwrap())
    }

    pub fn manifest_report(&self) -> ManifestReport {
        self.manifests().report(&self.override_dir)
    }

    fn reload_manifests(&self) {
        let loaded = Arc::new(ManifestSet::with_overrides(&self.override_dir));
        *self.manifests.write().unwrap() = loaded;
    }
}

pub(crate) trait AgentHost: Send + Sync + 'static {
    fn agents(&self) -> &AgentService;
    fn pane_info(&self, pane: &PaneId) -> Option<PaneInfo>;
    fn pane_infos(&self) -> Vec<PaneInfo>;
    fn find_pane(self: &Arc<Self>, target: &str) -> Result<PaneInfo>;
    fn write_input(&self, pane: &PaneId, bytes: Bytes) -> Result<()>;
    fn bracketed_paste(&self, pane: &PaneId) -> bool;
    fn output_quiet_for(&self, pane: &PaneId) -> Option<Duration>;
    fn registration_changed(
        self: &Arc<Self>,
        pane: &PaneId,
        name: Option<&str>,
        kind: Option<&str>,
    );
    fn manifests_changed(self: &Arc<Self>);
    fn detection(&self, pane: &PaneId) -> Option<PaneDetection>;
    fn subscribe(&self) -> broadcast::Receiver<(Arc<Event>, Frame)>;
    fn mark_seen(self: &Arc<Self>, pane: &PaneId, reset: bool);
    fn resumes_command(&self, pane: &PaneId) -> bool;
    fn read_text(
        &self,
        pane: &PaneId,
        source: ReadSource,
        lines: Option<usize>,
        ansi: bool,
    ) -> Option<String>;
    fn focus_pane(self: &Arc<Self>, pane: &PaneInfo) -> Result<()>;
    fn emit(&self, kind: &str, pane: &PaneInfo, data: serde_json::Value);
}

type EventReceiver = broadcast::Receiver<(Arc<Event>, Frame)>;

fn describe<H: AgentHost>(host: &Arc<H>, pane: &PaneInfo) -> AgentInfo {
    let registry = host.agents().registry.lock().unwrap();
    agent_info(pane, registry.entry(&pane.id))
}

fn running(pane: &PaneInfo) -> bool {
    matches!(pane.status, PaneStatus::Running)
}

fn sync_registration<H: AgentHost>(host: &Arc<H>, pane: &PaneId) {
    let entry = host.agents().registry.lock().unwrap().entry(pane).cloned();
    host.registration_changed(
        pane,
        entry.as_ref().and_then(AgentEntry::visible_name),
        entry.as_ref().and_then(|entry| entry.kind.as_deref()),
    );
    host.agents().persist();
}

pub(crate) fn restore<H: AgentHost>(host: &Arc<H>) {
    let service = host.agents();
    let Ok(text) = std::fs::read_to_string(&service.store) else {
        return;
    };
    let stored: Vec<StoredAgent> = serde_json::from_str(&text).unwrap_or_default();
    let mut restored = Vec::new();
    for record in stored {
        let resumed = host
            .pane_info(&record.pane)
            .is_some_and(|info| running(&info))
            && host.resumes_command(&record.pane);
        if !resumed {
            continue;
        }
        let entry = AgentEntry {
            name: record.name,
            reporting: record.kind.is_some(),
            kind: record.kind,
            report_to: record
                .report_to
                .filter(|pane| host.pane_info(pane).is_some()),
            reported: None,
        };
        if service
            .registry
            .lock()
            .unwrap()
            .restore(&record.pane, entry)
        {
            restored.push(record.pane);
        }
    }
    for pane in &restored {
        sync_registration(host, pane);
    }
    service.persist();
}

pub fn state_source(detection: &PaneDetection) -> StateSource {
    if detection.reported {
        StateSource::Reported
    } else if detection.held.program_state().is_some() {
        StateSource::Screen
    } else {
        StateSource::OutputTiming
    }
}

fn explain<H: AgentHost>(host: &Arc<H>, target: &str) -> Result<AgentExplanation> {
    let info = resolve(host, target)?;
    let detection = host
        .detection(&info.id)
        .ok_or_else(|| coded(ERR_NOT_FOUND, format!("pane {} is gone", info.id)))?;
    let info = current(host, &info.id)?;
    Ok(AgentExplanation {
        agent: describe(host, &info),
        source: state_source(&detection),
        detection,
    })
}

fn submission_bytes(text: &str, bracketed_paste: bool) -> Vec<u8> {
    if bracketed_paste {
        let text = text.replace("\x1b[201~", "");
        let mut bytes = Vec::with_capacity(text.len() + PASTE_START.len() + PASTE_END.len());
        bytes.extend_from_slice(PASTE_START);
        bytes.extend_from_slice(text.as_bytes());
        bytes.extend_from_slice(PASTE_END);
        bytes
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

async fn submit<H: AgentHost>(host: &Arc<H>, pane: &PaneId, text: &str) -> Result<()> {
    let _ordered = host.agents().submit.lock().await;
    let bytes = submission_bytes(text, host.bracketed_paste(pane));
    host.write_input(pane, Bytes::from(bytes))?;
    tokio::time::sleep(SUBMIT_ENTER_DELAY).await;
    host.write_input(pane, Bytes::from_static(b"\r"))
}

pub fn report_line(
    name: &str,
    pane: &PaneId,
    state: &str,
    kind: Option<ProgramBlockedKind>,
) -> String {
    let kind = match kind {
        Some(ProgramBlockedKind::Permission) => " kind=\"permission\"",
        Some(ProgramBlockedKind::Question) => " kind=\"question\"",
        Some(ProgramBlockedKind::Auth) => " kind=\"auth\"",
        None => "",
    };
    format!("<hl-agent from=\"{name}\" pane=\"{pane}\" state=\"{state}\"{kind}/>")
}

async fn send_report<H: AgentHost>(
    host: &Arc<H>,
    entry: &AgentEntry,
    pane: &PaneId,
    state: &str,
    kind: Option<ProgramBlockedKind>,
) {
    let Some(report_to) = &entry.report_to else {
        return;
    };
    let _ = submit(
        host,
        report_to,
        &report_line(&entry.name, pane, state, kind),
    )
    .await;
}

async fn reap<H: AgentHost>(host: &Arc<H>) {
    let panes = host.agents().registry.lock().unwrap().panes();
    for pane in panes {
        if host.pane_info(&pane).is_some_and(|info| running(&info)) {
            continue;
        }
        let removed = host.agents().registry.lock().unwrap().remove(&pane);
        sync_registration(host, &pane);
        if let Some(entry) = removed
            && entry.reporting
        {
            send_report(host, &entry, &pane, "exited", None).await;
        }
    }
}

async fn report_state<H: AgentHost>(host: &Arc<H>, pane: &PaneId, state: AgentState) {
    let entry = {
        let mut registry = host.agents().registry.lock().unwrap();
        let Some(entry) = registry.entries.get_mut(pane) else {
            return;
        };
        if !entry.reporting {
            return;
        }
        match state {
            AgentState::Done | AgentState::Blocked => {
                if entry.reported == Some(state) {
                    return;
                }
                entry.reported = Some(state);
                entry.clone()
            }
            AgentState::Unknown => return,
            _ => {
                entry.reported = None;
                return;
            }
        }
    };
    let kind = host
        .pane_info(pane)
        .and_then(|info| agent_blocked_kind(&info));
    send_report(host, &entry, pane, state.as_str(), kind).await;
}

fn event_state(event: &Event) -> Option<AgentState> {
    if event.kind != "pane_activity_changed" {
        return None;
    }
    serde_json::from_value::<PaneActivity>(event.data.get("activity")?.clone())
        .ok()
        .map(activity_state)
}

pub(crate) fn spawn_reporter<H: AgentHost>(host: &Arc<H>) {
    let mut events = host.subscribe();
    let host = Arc::downgrade(host);
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok((event, _)) => Some(event),
                Err(broadcast::error::RecvError::Lagged(_)) => None,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let Some(host) = host.upgrade() else {
                break;
            };
            if host.agents().registry.lock().unwrap().is_empty() {
                continue;
            }
            match event {
                Some(event) => match event.kind.as_str() {
                    "pane_activity_changed" => {
                        if let (Some(pane), Some(state)) = (&event.pane, event_state(&event)) {
                            report_state(&host, pane, state).await;
                        }
                    }
                    "pane_exited" | "pane_closed" | "window_closed" | "session_destroyed" => {
                        reap(&host).await;
                    }
                    _ => {}
                },
                None => {
                    reap(&host).await;
                    let panes = host.agents().registry.lock().unwrap().panes();
                    for pane in panes {
                        if let Some(info) = host.pane_info(&pane) {
                            report_state(&host, &pane, agent_state(&info)).await;
                        }
                    }
                }
            }
        }
    });
}

fn last_text_lines(text: &[u8], lines: Option<usize>) -> Vec<u8> {
    let text = String::from_utf8_lossy(text);
    let kept = text.trim_end_matches(['\r', '\n', ' ']);
    let Some(lines) = lines else {
        return format!("{kept}\n").into_bytes();
    };
    let all: Vec<&str> = kept.lines().collect();
    let tail = &all[all.len().saturating_sub(lines)..];
    format!("{}\n", tail.join("\n")).into_bytes()
}

fn resolve<H: AgentHost>(host: &Arc<H>, target: &str) -> Result<PaneInfo> {
    if target.trim().is_empty() {
        return Err(coded(ERR_NOT_FOUND, "an agent target must not be empty"));
    }
    let named = host
        .agents()
        .registry
        .lock()
        .unwrap()
        .pane_for_name(target)
        .cloned();
    if let Some(info) = named.and_then(|pane| host.pane_info(&pane)) {
        return Ok(info);
    }
    host.find_pane(target).map_err(|_| {
        coded(
            ERR_NOT_FOUND,
            format!("no live agent name or pane matches {target}"),
        )
    })
}

fn current<H: AgentHost>(host: &Arc<H>, pane: &PaneId) -> Result<PaneInfo> {
    host.pane_info(pane)
        .ok_or_else(|| coded(ERR_NOT_FOUND, format!("pane {pane} is gone")))
}

enum Wake {
    Event(Arc<Event>),
    Lagged,
    Deadline,
}

async fn next_pane_event(
    events: &mut EventReceiver,
    pane: &PaneId,
    deadline: Option<Instant>,
) -> Result<Wake> {
    loop {
        let received = match deadline {
            Some(deadline) => match tokio::time::timeout_at(deadline, events.recv()).await {
                Ok(received) => received,
                Err(_) => return Ok(Wake::Deadline),
            },
            None => events.recv().await,
        };
        match received {
            Ok((event, _)) if event.pane.as_ref() == Some(pane) => return Ok(Wake::Event(event)),
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => return Ok(Wake::Lagged),
            Err(broadcast::error::RecvError::Closed) => bail!("mux server is shutting down"),
        }
    }
}

fn until_or_default(until: Vec<AgentState>) -> Vec<AgentState> {
    if until.is_empty() {
        DEFAULT_UNTIL.to_vec()
    } else {
        until
    }
}

fn timeout_error(pane: &PaneId, waiting_for: &str) -> eyre::Report {
    coded(
        ERR_TIMEOUT,
        format!("pane {pane} did not reach {waiting_for} in time"),
    )
}

fn until_text(until: &[AgentState]) -> String {
    until
        .iter()
        .map(|state| state.as_str())
        .collect::<Vec<_>>()
        .join("|")
}

async fn wait_for_state<H: AgentHost>(
    host: &Arc<H>,
    events: &mut EventReceiver,
    pane: &PaneId,
    until: &[AgentState],
    deadline: Option<Instant>,
) -> Result<AgentInfo> {
    loop {
        let info = current(host, pane)?;
        if until.contains(&agent_state(&info)) {
            return Ok(describe(host, &info));
        }
        if !running(&info) {
            return Err(coded(ERR_EXITED, format!("pane {pane} is not running")));
        }
        if let Wake::Deadline = next_pane_event(events, pane, deadline).await? {
            return Err(timeout_error(pane, &until_text(until)));
        }
    }
}

fn find_plain_pane<H: AgentHost>(host: &Arc<H>, target: &str) -> Result<PaneInfo> {
    host.find_pane(target)
        .map_err(|error| coded(ERR_PANE_NOT_FOUND, format!("pane {target}: {error}")))
}

pub fn matching_line<'a>(snapshot: &'a str, text: &str) -> Option<&'a str> {
    snapshot.lines().rev().find(|line| line.contains(text))
}

async fn wait_output<H: AgentHost>(
    host: &Arc<H>,
    pane: &str,
    text: &str,
    lines: Option<usize>,
    timeout_ms: Option<u64>,
) -> Result<PaneReply> {
    if text.is_empty() {
        return Err(coded(ERR_INVALID_REQUEST, "--match text is empty"));
    }
    if lines == Some(0) {
        return Err(coded(ERR_INVALID_REQUEST, "--lines must be at least 1"));
    }
    let pane = find_plain_pane(host, pane)?.id;
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let service = host.agents();
    let _waiter = OutputWaiter::new(service);
    loop {
        let notified = service.output.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let snapshot = host
            .read_text(&pane, ReadSource::RecentUnwrapped, lines, false)
            .ok_or_else(|| coded(ERR_PANE_NOT_FOUND, format!("pane {pane} is gone")))?;
        if let Some(line) = matching_line(&snapshot, text) {
            return Ok(PaneReply {
                pane,
                line: Some(line.trim_end().to_owned()),
            });
        }
        if !host.pane_info(&pane).is_some_and(|info| running(&info)) {
            return Err(coded(
                ERR_EXITED,
                format!("pane {pane} ended before its output matched"),
            ));
        }
        let now = Instant::now();
        if deadline.is_some_and(|deadline| now >= deadline) {
            return Err(coded(
                ERR_TIMEOUT,
                format!("pane {pane} did not print {text:?} in time"),
            ));
        }
        let recheck = now + OUTPUT_WAIT_RECHECK;
        let wake = deadline.map_or(recheck, |deadline| deadline.min(recheck));
        if tokio::time::timeout_at(wake, notified).await.is_ok() {
            tokio::time::sleep(OUTPUT_WAIT_COALESCE).await;
        }
    }
}

async fn start<H: AgentHost>(
    host: &Arc<H>,
    name: String,
    kind: String,
    pane: String,
    args: Vec<String>,
    timeout_ms: Option<u64>,
    report_to: Option<String>,
) -> Result<AgentInfo> {
    require_valid_name(&name)?;
    let executable = require_executable(&kind)?;
    let timeout = start_timeout(timeout_ms)?;
    let target = host.find_pane(&pane).map_err(|error| {
        coded(
            ERR_NOT_FOUND,
            format!("start pane {pane} not found: {error}"),
        )
    })?;
    if !running(&target) {
        return Err(coded(
            ERR_PANE_BUSY,
            format!("pane {} is not running", target.id),
        ));
    }
    let registered = host
        .agents()
        .registry
        .lock()
        .unwrap()
        .entry(&target.id)
        .is_some();
    let present = target
        .program_records
        .iter()
        .find_map(|record| record.app.clone())
        .or_else(|| (!target.program_records.is_empty()).then(|| "an agent".to_owned()))
        .or_else(|| {
            (!registered)
                .then(|| host.detection(&target.id))
                .flatten()
                .and_then(|detection| detection.agent)
        });
    if let Some(present) = present {
        return Err(coded(
            ERR_PANE_BUSY,
            format!("pane {} already runs {present}", target.id),
        ));
    }
    let quiet_deadline = Instant::now() + START_SHELL_QUIET_WAIT;
    loop {
        let quiet = host.output_quiet_for(&target.id).ok_or_else(|| {
            coded(
                ERR_EXITED,
                format!("pane {} closed before the start", target.id),
            )
        })?;
        if quiet >= START_SHELL_QUIET {
            break;
        }
        if Instant::now() >= quiet_deadline {
            return Err(coded(
                ERR_PANE_BUSY,
                format!(
                    "pane {} kept printing output; start needs {} ms without output",
                    target.id,
                    START_SHELL_QUIET.as_millis()
                ),
            ));
        }
        tokio::time::sleep(START_SHELL_QUIET - quiet).await;
    }
    let target = current(host, &target.id)?;
    let report_to = report_to
        .map(|report_to| {
            host.find_pane(&report_to).map_err(|error| {
                coded(
                    ERR_NOT_FOUND,
                    format!("report pane {report_to} not found: {error}"),
                )
            })
        })
        .transpose()?
        .map(|info| info.id)
        .filter(|report_to| *report_to != target.id);
    let pane = target.id.clone();
    host.agents().registry.lock().unwrap().register(
        &pane,
        AgentEntry {
            name: name.clone(),
            kind: Some(kind.clone()),
            report_to,
            reporting: false,
            reported: None,
        },
    )?;
    sync_registration(host, &pane);
    let release = |host: &Arc<H>| {
        host.agents().registry.lock().unwrap().remove(&pane);
        sync_registration(host, &pane);
    };
    let enable_reports = |host: &Arc<H>, reported: Option<AgentState>| {
        if let Some(entry) = host
            .agents()
            .registry
            .lock()
            .unwrap()
            .entries
            .get_mut(&pane)
        {
            entry.reporting = true;
            entry.reported = reported;
        }
    };

    let mut events = host.subscribe();
    let deadline = Instant::now() + timeout;
    let typed = start_command_line(executable, &args, cfg!(windows));
    let line = format!("{typed}\r");
    if let Err(error) = host.write_input(&pane, Bytes::from(line)) {
        release(host);
        return Err(error);
    }
    host.emit(
        "agent_changed",
        &target,
        serde_json::json!({"change": "registered", "name": name, "kind": kind}),
    );

    loop {
        let Some(info) = host.pane_info(&pane).filter(running) else {
            release(host);
            return Err(coded(
                ERR_EXITED,
                format!("pane {pane} exited while starting {name}"),
            ));
        };
        let state = agent_state(&info);
        if info.output_bytes > target.output_bytes {
            if state == AgentState::Blocked {
                enable_reports(host, Some(AgentState::Blocked));
                return Err(coded(
                    ERR_NOT_READY,
                    format!("agent {name} in pane {pane} is blocked during startup"),
                ));
            }
            let failure = info
                .program_records
                .is_empty()
                .then(|| {
                    host.read_text(
                        &pane,
                        ReadSource::RecentUnwrapped,
                        Some(START_FAILURE_LINES),
                        false,
                    )
                })
                .flatten()
                .and_then(|text| launch_failure(&text, executable, &typed));
            if let Some(failure) = failure {
                release(host);
                return Err(coded(
                    ERR_NOT_READY,
                    format!("{executable} did not start in pane {pane}: {failure}"),
                ));
            }
            let ready = if info.program_records.is_empty() {
                host.output_quiet_for(&pane)
                    .is_some_and(|quiet| quiet >= START_QUIET)
            } else {
                matches!(state, AgentState::Idle | AgentState::Done)
            };
            if ready {
                host.mark_seen(&pane, true);
                enable_reports(host, Some(AgentState::Done));
                return Ok(describe(host, &current(host, &pane)?));
            }
        }
        let now = Instant::now();
        if now >= deadline {
            enable_reports(host, None);
            return Err(timeout_error(&pane, "ready"));
        }
        next_pane_event(&mut events, &pane, Some(deadline.min(now + START_POLL))).await?;
    }
}

async fn prompt<H: AgentHost>(
    host: &Arc<H>,
    target: String,
    text: String,
    wait: bool,
    until: Vec<AgentState>,
    timeout_ms: Option<u64>,
) -> Result<AgentInfo> {
    if !wait && !until.is_empty() {
        return Err(coded(ERR_INVALID_REQUEST, "--until requires --wait"));
    }
    if text.is_empty() {
        return Err(coded(ERR_INVALID_REQUEST, "prompt text is empty"));
    }
    let info = resolve(host, &target)?;
    let pane = info.id.clone();
    let before = agent_state(&info);
    if before == AgentState::Blocked {
        return Err(coded(
            ERR_BLOCKED,
            format!("agent in pane {pane} is blocked; nothing was sent"),
        ));
    }
    let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut events = host.subscribe();
    submit(host, &pane, &text).await?;
    if !wait {
        return Ok(describe(host, &current(host, &pane)?));
    }
    if before != AgentState::Working {
        let stall = Instant::now() + Duration::from_millis(PROMPT_STALL_TIMEOUT_MS);
        let limit = deadline.map_or(stall, |deadline| deadline.min(stall));
        let active = |state| matches!(state, AgentState::Working | AgentState::Blocked);
        loop {
            if active(agent_state(&current(host, &pane)?)) {
                break;
            }
            match next_pane_event(&mut events, &pane, Some(limit)).await? {
                Wake::Event(event) => {
                    if event_state(&event).is_some_and(active) {
                        break;
                    }
                }
                Wake::Lagged => {}
                Wake::Deadline if limit < stall => {
                    return Err(timeout_error(&pane, "working"));
                }
                Wake::Deadline => {
                    return Err(coded(
                        ERR_PROMPT_STALLED,
                        format!(
                            "pane {pane} showed no working or blocked state within {PROMPT_STALL_TIMEOUT_MS} ms"
                        ),
                    ));
                }
            }
        }
    }
    wait_for_state(host, &mut events, &pane, &until_or_default(until), deadline).await
}

fn rename<H: AgentHost>(host: &Arc<H>, target: &str, name: Option<String>) -> Result<AgentInfo> {
    let info = resolve(host, target)?;
    let data = match name {
        Some(name) => {
            if !running(&info) {
                return Err(coded(
                    ERR_NOT_FOUND,
                    format!("pane {} is not running", info.id),
                ));
            }
            let previous = host
                .agents()
                .registry
                .lock()
                .unwrap()
                .rename(&info.id, &name)?;
            serde_json::json!({"change": "renamed", "name": name, "previous": previous})
        }
        None => {
            let previous = host.agents().registry.lock().unwrap().clear_name(&info.id);
            serde_json::json!({"change": "released", "name": null, "previous": previous})
        }
    };
    sync_registration(host, &info.id);
    host.emit("agent_changed", &info, data);
    Ok(describe(host, &host.pane_info(&info.id).unwrap_or(info)))
}

fn list<H: AgentHost>(host: &Arc<H>) -> Vec<AgentInfo> {
    let panes = host.pane_infos();
    let registry = host.agents().registry.lock().unwrap();
    let mut agents: Vec<_> = panes
        .iter()
        .filter(|pane| {
            registry.entry(&pane.id).is_some()
                || (running(pane) && !pane.program_records.is_empty())
        })
        .map(|pane| agent_info(pane, registry.entry(&pane.id)))
        .collect();
    agents.sort_by(|left, right| {
        (left.name.is_none(), &left.name, left.pane.as_str()).cmp(&(
            right.name.is_none(),
            &right.name,
            right.pane.as_str(),
        ))
    });
    agents
}

pub(crate) async fn handle<H: AgentHost>(
    host: Arc<H>,
    request: AgentRequest,
) -> Result<AgentResponse> {
    reap(&host).await;
    match request {
        AgentRequest::List => Ok(AgentResponse::Agents(list(&host))),
        AgentRequest::Get { target } => {
            let info = resolve(&host, &target)?;
            Ok(AgentResponse::Agent(describe(&host, &info)))
        }
        AgentRequest::Rename { target, name } => {
            rename(&host, &target, name).map(AgentResponse::Agent)
        }
        AgentRequest::Start {
            name,
            kind,
            pane,
            args,
            timeout_ms,
            report_to,
        } => start(&host, name, kind, pane, args, timeout_ms, report_to)
            .await
            .map(AgentResponse::Agent),
        AgentRequest::Prompt {
            target,
            text,
            wait,
            until,
            timeout_ms,
        } => prompt(&host, target, text, wait, until, timeout_ms)
            .await
            .map(AgentResponse::Agent),
        AgentRequest::SendKeys { target, keys } => {
            let bytes = keys_to_bytes(&keys)?;
            let info = resolve(&host, &target)?;
            host.write_input(&info.id, Bytes::from(bytes))?;
            Ok(AgentResponse::Agent(describe(&host, &info)))
        }
        AgentRequest::Wait {
            target,
            until,
            timeout_ms,
        } => {
            let info = resolve(&host, &target)?;
            let deadline = timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms));
            let mut events = host.subscribe();
            wait_for_state(
                &host,
                &mut events,
                &info.id,
                &until_or_default(until),
                deadline,
            )
            .await
            .map(AgentResponse::Agent)
        }
        AgentRequest::Explain { target } => explain(&host, &target)
            .map(Box::new)
            .map(AgentResponse::Explanation),
        AgentRequest::Focus { target } => {
            let info = resolve(&host, &target)?;
            host.focus_pane(&info)?;
            host.mark_seen(&info.id, false);
            Ok(AgentResponse::Agent(describe(
                &host,
                &current(&host, &info.id)?,
            )))
        }
        AgentRequest::Read {
            target,
            source,
            lines,
            ansi,
        } => {
            let info = resolve(&host, &target)?;
            let ansi = ansi && source != ReadSource::Detection;
            host.read_text(&info.id, source, lines, ansi)
                .map(AgentResponse::Text)
                .ok_or_else(|| coded(ERR_NOT_FOUND, format!("pane {} is gone", info.id)))
        }
        AgentRequest::PaneSendText { pane, text } => {
            let pane = find_plain_pane(&host, &pane)?.id;
            let _ordered = host.agents().submit.lock().await;
            host.write_input(&pane, Bytes::from(text))?;
            Ok(AgentResponse::Pane(PaneReply { pane, line: None }))
        }
        AgentRequest::PaneRun { pane, command } => {
            if command.is_empty() {
                return Err(coded(ERR_INVALID_REQUEST, "command is empty"));
            }
            let pane = find_plain_pane(&host, &pane)?.id;
            submit(&host, &pane, &command).await?;
            Ok(AgentResponse::Pane(PaneReply { pane, line: None }))
        }
        AgentRequest::PaneWaitOutput {
            pane,
            text,
            lines,
            timeout_ms,
        } => wait_output(&host, &pane, &text, lines, timeout_ms)
            .await
            .map(AgentResponse::Pane),
        AgentRequest::Manifests => Ok(AgentResponse::Manifests(host.agents().manifest_report())),
        AgentRequest::ReloadManifests => {
            host.agents().reload_manifests();
            host.manifests_changed();
            Ok(AgentResponse::Manifests(host.agents().manifest_report()))
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum AgentCommand {
    #[command(about = "Start an agent in an existing shell pane and wait until it is ready")]
    Start {
        name: String,
        #[arg(long)]
        kind: String,
        #[arg(long)]
        pane: String,
        #[arg(long, value_name = "MS", help = "Startup timeout, 3001 to 300000")]
        timeout: Option<u64>,
        #[arg(
            long,
            value_name = "PANE",
            help = "Pane that receives state reports; defaults to $HL_MUX_PANE"
        )]
        report_to: Option<String>,
        #[arg(
            long,
            conflicts_with = "report_to",
            help = "Start without a report pane even when $HL_MUX_PANE is set"
        )]
        no_report: bool,
        #[arg(last = true)]
        args: Vec<String>,
    },
    #[command(visible_alias = "ls", about = "List agents as JSON")]
    List,
    #[command(about = "Print one agent as JSON")]
    Get { target: String },
    #[command(about = "Name the agent in a pane, or clear its name")]
    Rename {
        target: String,
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        name: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    #[command(about = "Submit text followed by Enter to an agent")]
    Prompt {
        target: String,
        text: String,
        #[arg(long)]
        wait: bool,
        #[arg(long, value_enum, value_name = "STATUS", requires = "wait")]
        until: Vec<AgentState>,
        #[arg(long, value_name = "MS")]
        timeout: Option<u64>,
    },
    #[command(about = "Send logical keys such as enter, up, esc, or ctrl+c to an agent")]
    SendKeys {
        target: String,
        #[arg(required = true)]
        keys: Vec<String>,
    },
    #[command(about = "Print an agent pane's text")]
    Read {
        target: String,
        #[arg(long, value_enum, default_value_t = ReadSource::Recent)]
        source: ReadSource,
        #[arg(
            long,
            help = "Last N lines; recent sources default to 80, visible and detection to all"
        )]
        lines: Option<usize>,
        #[arg(long, value_enum, default_value_t = ReadFormat::Text)]
        format: ReadFormat,
    },
    #[command(about = "Print the skill file that teaches a coding agent these commands")]
    Skill {
        #[arg(
            long,
            value_name = "DIR",
            help = "Write DIR/hyperlattice-mux/SKILL.md instead of printing"
        )]
        install: Option<PathBuf>,
        #[arg(long, requires = "install", help = "Replace a different existing file")]
        force: bool,
    },
    #[command(about = "Focus an agent's pane and mark its completion as seen")]
    Focus { target: String },
    #[command(about = "Wait until an agent reaches a state")]
    Wait {
        target: String,
        #[arg(long, value_enum, value_name = "STATUS")]
        until: Vec<AgentState>,
        #[arg(long, value_name = "MS")]
        timeout: Option<u64>,
    },
    #[command(about = "Show which detection rule classifies a pane's screen, or a saved screen")]
    Explain {
        #[arg(required_unless_present = "file", conflicts_with_all = ["file", "agent"])]
        target: Option<String>,
        #[arg(long, value_name = "PATH", requires = "agent")]
        file: Option<PathBuf>,
        #[arg(long, value_name = "LABEL", requires = "file")]
        agent: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        verbose: bool,
    },
    #[command(about = "List the detection manifests the server has loaded")]
    Manifests {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Reload detection manifests and the override directory")]
    ReloadManifests {
        #[arg(long)]
        json: bool,
    },
}

impl AgentCommand {
    pub fn is_local(&self) -> bool {
        matches!(
            self,
            Self::Explain { file: Some(_), .. } | Self::Skill { .. }
        )
    }

    pub fn needs_v2(&self) -> bool {
        matches!(self, Self::Focus { .. } | Self::Read { .. })
    }

    pub fn needs_detection(&self) -> bool {
        matches!(
            self,
            Self::Explain { .. } | Self::Manifests { .. } | Self::ReloadManifests { .. }
        )
    }
}

pub fn install_skill(dir: &Path, force: bool) -> Result<PathBuf> {
    let path = dir.join(SKILL_NAME).join(SKILL_FILE);
    match std::fs::read_to_string(&path) {
        Ok(existing) if existing == SKILL => return Ok(path),
        Ok(_) if !force => bail!(
            "{} exists with different content; pass --force to replace it",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData && !force => bail!(
            "{} exists with different content; pass --force to replace it",
            path.display()
        ),
        _ => {}
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, SKILL)?;
    Ok(path)
}

pub fn run_local_agent_command(root: &Path, command: AgentCommand) -> Result<()> {
    if let AgentCommand::Skill { install, force } = command {
        match install {
            Some(dir) => println!("{}", install_skill(&dir, force)?.display()),
            None => print!("{SKILL}"),
        }
        return Ok(());
    }
    let AgentCommand::Explain {
        file: Some(file),
        agent: Some(agent),
        json,
        verbose,
        ..
    } = command
    else {
        bail!("agent command needs a mux server");
    };
    let explanation = ManifestSet::with_overrides(&override_dir(root))
        .explain_file(&file, &agent)
        .map_err(|error| eyre!("could not read {}: {error}", file.display()))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&explanation)?);
    } else {
        print!("{}", explanation.render_text(verbose));
    }
    Ok(())
}

fn print_manifests(report: &ManifestReport, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
    } else {
        print!("{}", report.render_text());
    }
    Ok(())
}

pub async fn agent_request(client: &MuxClient, request: AgentRequest) -> Result<AgentResponse> {
    match client.request(Request::Agent(request)).await? {
        Response::Agent(response) => Ok(response),
        _ => bail!("unexpected mux response"),
    }
}

async fn agent_request_one(client: &MuxClient, request: AgentRequest) -> Result<AgentInfo> {
    match agent_request(client, request).await? {
        AgentResponse::Agent(agent) => Ok(agent),
        _ => bail!("unexpected mux response"),
    }
}

async fn default_report_pane(client: &MuxClient) -> Option<String> {
    let pane = std::env::var(REPORT_PANE_ENV)
        .ok()
        .filter(|pane| !pane.is_empty())?;
    client
        .request(Request::InspectPane {
            target: pane.clone(),
            session: None,
            since_revision: None,
        })
        .await
        .is_ok()
        .then_some(pane)
}

pub async fn pane_request(client: &MuxClient, request: AgentRequest) -> Result<PaneReply> {
    match agent_request(client, request).await? {
        AgentResponse::Pane(reply) => Ok(reply),
        _ => bail!("unexpected mux response"),
    }
}

pub async fn run_agent_command(client: &Arc<MuxClient>, command: AgentCommand) -> Result<()> {
    let agent = match command {
        AgentCommand::List => {
            let AgentResponse::Agents(agents) = agent_request(client, AgentRequest::List).await?
            else {
                bail!("unexpected mux response");
            };
            println!("{}", serde_json::to_string_pretty(&agents)?);
            return Ok(());
        }
        AgentCommand::Explain {
            target,
            json,
            verbose,
            ..
        } => {
            let target = target.ok_or_else(|| coded(ERR_INVALID_REQUEST, "pass a target"))?;
            let AgentResponse::Explanation(explanation) =
                agent_request(client, AgentRequest::Explain { target }).await?
            else {
                bail!("unexpected mux response");
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&explanation)?);
            } else {
                print!("{}", explanation.render_text(verbose));
            }
            return Ok(());
        }
        AgentCommand::Manifests { json } | AgentCommand::ReloadManifests { json } => {
            let request = if matches!(command, AgentCommand::Manifests { .. }) {
                AgentRequest::Manifests
            } else {
                AgentRequest::ReloadManifests
            };
            let AgentResponse::Manifests(report) = agent_request(client, request).await? else {
                bail!("unexpected mux response");
            };
            return print_manifests(&report, json);
        }
        AgentCommand::Read {
            target,
            source,
            lines,
            format,
        } => {
            let AgentResponse::Text(text) = agent_request(
                client,
                AgentRequest::Read {
                    target,
                    source,
                    lines,
                    ansi: format == ReadFormat::Ansi,
                },
            )
            .await?
            else {
                bail!("unexpected mux response");
            };
            std::io::stdout().write_all(text.as_bytes())?;
            std::io::stdout().flush()?;
            return Ok(());
        }
        AgentCommand::Skill { .. } => bail!("agent skill does not use a mux server"),
        AgentCommand::Start {
            name,
            kind,
            pane,
            timeout,
            report_to,
            no_report,
            args,
        } => {
            require_valid_name(&name)?;
            require_executable(&kind)?;
            start_timeout(timeout)?;
            let report_to = match report_to {
                Some(report_to) => Some(report_to),
                None if no_report => None,
                None => default_report_pane(client).await,
            };
            agent_request_one(
                client,
                AgentRequest::Start {
                    name,
                    kind,
                    pane,
                    args,
                    timeout_ms: timeout,
                    report_to,
                },
            )
            .await?
        }
        AgentCommand::Get { target } => {
            agent_request_one(client, AgentRequest::Get { target }).await?
        }
        AgentCommand::Focus { target } => {
            agent_request_one(client, AgentRequest::Focus { target }).await?
        }
        AgentCommand::Rename {
            target,
            name,
            clear,
        } => {
            let name = if clear { None } else { name };
            if let Some(name) = &name {
                require_valid_name(name)?;
            }
            agent_request_one(client, AgentRequest::Rename { target, name }).await?
        }
        AgentCommand::Prompt {
            target,
            text,
            wait,
            until,
            timeout,
        } => {
            agent_request_one(
                client,
                AgentRequest::Prompt {
                    target,
                    text,
                    wait,
                    until,
                    timeout_ms: timeout,
                },
            )
            .await?
        }
        AgentCommand::SendKeys { target, keys } => {
            keys_to_bytes(&keys)?;
            agent_request_one(client, AgentRequest::SendKeys { target, keys }).await?
        }
        AgentCommand::Wait {
            target,
            until,
            timeout,
        } => {
            agent_request_one(
                client,
                AgentRequest::Wait {
                    target,
                    until,
                    timeout_ms: timeout,
                },
            )
            .await?
        }
    };
    println!("{}", serde_json::to_string_pretty(&agent)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProgramStatusRecord;

    #[test]
    fn read_keeps_the_last_lines_that_have_text() {
        let screen = b"one\ntwo\nthree\n\n   \n\n";
        assert_eq!(last_text_lines(screen, Some(2)), b"two\nthree\n");
        assert_eq!(last_text_lines(screen, Some(9)), b"one\ntwo\nthree\n");
        assert_eq!(last_text_lines(screen, None), b"one\ntwo\nthree\n");
    }

    fn pane(activity: PaneActivity) -> PaneInfo {
        PaneInfo {
            id: PaneId::new(),
            session: SessionId::new(),
            window: None,
            label: None,
            status: PaneStatus::Running,
            activity,
            program_records: Vec::new(),
            rows: 24,
            cols: 80,
            output_bytes: 0,
            pid: None,
            cwd: Some("/work".into()),
            command: Vec::new(),
            title: None,
            input_locked: false,
            output_subscribers: 0,
            agent_name: None,
        }
    }

    fn record(state: ProgramState, kind: Option<ProgramBlockedKind>) -> ProgramStatusRecord {
        ProgramStatusRecord {
            id: String::new(),
            state,
            kind,
            progress: None,
            app: Some("claude".into()),
            title: None,
            message: None,
        }
    }

    fn code(error: eyre::Report) -> String {
        error.to_string().split(':').next().unwrap().to_owned()
    }

    #[test]
    fn names_follow_the_documented_pattern() {
        for name in ["a", "worker", "w1", "a_b-c", &"a".repeat(32)] {
            assert!(valid_agent_name(name), "{name}");
        }
        for name in [
            "",
            "1a",
            "-a",
            "_a",
            "Worker",
            "a b",
            "a.b",
            "é",
            &"a".repeat(33),
        ] {
            assert!(!valid_agent_name(name), "{name}");
        }
        assert_eq!(
            code(require_valid_name("Bad").unwrap_err()),
            ERR_NAME_INVALID
        );
    }

    #[test]
    fn kind_table_maps_to_canonical_executables() {
        assert_eq!(AGENT_KINDS.len(), 16);
        assert_eq!(agent_executable("claude"), Some("claude"));
        assert_eq!(agent_executable("cursor"), Some("cursor-agent"));
        assert_eq!(agent_executable("kiro"), Some("kiro-cli"));
        assert_eq!(agent_executable("Claude"), None);
        assert_eq!(
            code(require_executable("vim").unwrap_err()),
            ERR_KIND_UNKNOWN
        );
        for (index, entry) in AGENT_KINDS.iter().enumerate() {
            assert!(valid_agent_name(entry.kind));
            assert!(!entry.executable.contains(' '));
            assert!(
                AGENT_KINDS[..index]
                    .iter()
                    .all(|other| other.kind != entry.kind)
            );
        }
    }

    #[test]
    fn start_timeout_is_bounded() {
        assert_eq!(start_timeout(None).unwrap(), Duration::from_millis(30_000));
        assert!(start_timeout(Some(3_001)).is_ok());
        assert!(start_timeout(Some(300_000)).is_ok());
        assert_eq!(
            code(start_timeout(Some(3_000)).unwrap_err()),
            ERR_INVALID_REQUEST
        );
        assert!(start_timeout(Some(300_001)).is_err());
    }

    #[test]
    fn start_command_line_quotes_arguments() {
        let args = vec!["--model".to_owned(), "big one".to_owned(), String::new()];
        assert_eq!(
            start_command_line("claude", &args, false),
            "claude --model 'big one' ''"
        );
        assert_eq!(
            start_command_line("claude", &args, true),
            "claude --model \"big one\" \"\""
        );
        assert_eq!(start_command_line("pi", &[], false), "pi");
    }

    #[test]
    fn keys_are_all_validated_before_any_bytes_are_produced() {
        let keys = |keys: &[&str]| {
            keys_to_bytes(&keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>())
        };
        assert_eq!(keys(&["enter"]).unwrap(), b"\r");
        assert_eq!(keys(&["up", "esc", "ctrl+c"]).unwrap(), b"\x1b[A\x1b\x03");
        assert_eq!(keys(&["Ctrl+C", "ENTER"]).unwrap(), b"\x03\r");
        assert_eq!(keys(&["y", "Y", "space", "tab"]).unwrap(), b"yY \t");
        assert_eq!(keys(&["shift+tab", "ctrl+space"]).unwrap(), b"\x1b[Z\0");
        for bad in [&["enter", "nope"][..], &["ctrl+"], &["ctrl+cc"], &[""], &[]] {
            assert_eq!(code(keys(bad).unwrap_err()), ERR_KEY_INVALID, "{bad:?}");
        }
    }

    #[test]
    fn registry_resolves_names_and_keeps_them_unique() {
        let first = PaneId::new();
        let second = PaneId::new();
        let mut registry = AgentRegistry::default();
        assert_eq!(registry.rename(&first, "alpha").unwrap(), None);
        assert_eq!(registry.pane_for_name("alpha"), Some(&first));
        assert_eq!(registry.pane_for_name("beta"), None);
        assert_eq!(registry.name(&first).as_deref(), Some("alpha"));
        assert_eq!(
            code(registry.rename(&second, "alpha").unwrap_err()),
            ERR_NAME_TAKEN
        );
        assert_eq!(
            code(
                registry
                    .register(&second, AgentEntry::named("alpha".into()))
                    .unwrap_err()
            ),
            ERR_NAME_TAKEN
        );
        assert_eq!(
            code(
                registry
                    .register(&first, AgentEntry::named("other".into()))
                    .unwrap_err()
            ),
            ERR_PANE_BUSY
        );
        assert_eq!(
            registry.rename(&first, "alpha").unwrap().as_deref(),
            Some("alpha")
        );
        assert_eq!(
            registry.rename(&first, "beta").unwrap().as_deref(),
            Some("alpha")
        );
        assert_eq!(registry.pane_for_name("alpha"), None);
        registry
            .register(&second, AgentEntry::named("alpha".into()))
            .unwrap();
        assert_eq!(registry.remove(&first).unwrap().name, "beta");
        assert_eq!(registry.pane_for_name("beta"), None);
        assert!(!registry.is_empty());
    }

    #[test]
    fn state_maps_from_activity_and_status() {
        let cases = [
            (PaneActivity::Idle, AgentState::Idle),
            (PaneActivity::Running, AgentState::Working),
            (PaneActivity::Working, AgentState::Working),
            (PaneActivity::WaitingForApproval, AgentState::Blocked),
            (PaneActivity::WaitingForInput, AgentState::Blocked),
            (PaneActivity::Done, AgentState::Done),
            (PaneActivity::Error, AgentState::Error),
            (PaneActivity::Unknown, AgentState::Unknown),
            (PaneActivity::Exited, AgentState::Unknown),
        ];
        for (activity, state) in cases {
            assert_eq!(agent_state(&pane(activity)), state, "{activity:?}");
        }
        let mut exited = pane(PaneActivity::Done);
        exited.status = PaneStatus::Exited(0);
        assert_eq!(agent_state(&exited), AgentState::Unknown);

        let mut blocked = pane(PaneActivity::WaitingForInput);
        blocked.program_records = vec![record(
            ProgramState::Blocked,
            Some(ProgramBlockedKind::Question),
        )];
        assert_eq!(
            agent_blocked_kind(&blocked),
            Some(ProgramBlockedKind::Question)
        );
        assert_eq!(
            agent_blocked_kind(&pane(PaneActivity::WaitingForApproval)),
            Some(ProgramBlockedKind::Permission)
        );
        assert_eq!(agent_blocked_kind(&pane(PaneActivity::Working)), None);

        let mut entry = AgentEntry::named("worker".into());
        entry.kind = Some("claude".into());
        let info = agent_info(&blocked, Some(&entry));
        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json["state"], "blocked");
        assert_eq!(json["blocked_kind"], "question");
        assert_eq!(json["name"], "worker");
        assert_eq!(json["kind"], "claude");
        assert_eq!(json["app"], "claude");
        assert_eq!(json["cwd"], "/work");
        assert_eq!(agent_info(&blocked, None).name, None);
    }

    #[test]
    fn activity_events_carry_agent_state() {
        let mut event = Event::new("pane_activity_changed");
        event.data = serde_json::json!({"previous": "working", "activity": "waiting_for_approval"});
        assert_eq!(event_state(&event), Some(AgentState::Blocked));
        event.kind = "pane_idle".into();
        assert_eq!(event_state(&event), None);
    }

    #[test]
    fn submissions_use_bracketed_paste_only_when_enabled() {
        assert_eq!(submission_bytes("a\nb\r\nc", false), b"a\rb\rc");
        assert_eq!(
            submission_bytes("a\nb\x1b[201~c", true),
            b"\x1b[200~a\nbc\x1b[201~"
        );
    }

    #[derive(Debug, clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        command: AgentCommand,
    }

    fn parse(args: &[&str]) -> Result<AgentCommand, clap::Error> {
        use clap::Parser as _;
        Cli::try_parse_from(std::iter::once("agent").chain(args.iter().copied()))
            .map(|cli| cli.command)
    }

    #[test]
    fn cli_arguments_parse() {
        use clap::CommandFactory as _;
        Cli::command().debug_assert();
        let AgentCommand::Start {
            name,
            kind,
            pane,
            timeout,
            args,
            ..
        } = parse(&[
            "start",
            "worker",
            "--kind",
            "claude",
            "--pane",
            "p1",
            "--timeout",
            "5000",
            "--",
            "--model",
            "x",
        ])
        .unwrap()
        else {
            panic!("unexpected command");
        };
        assert_eq!(
            (name.as_str(), kind.as_str(), pane.as_str()),
            ("worker", "claude", "p1")
        );
        assert_eq!(timeout, Some(5000));
        assert_eq!(args, ["--model", "x"]);
        assert!(parse(&["prompt", "worker", "hi", "--until", "done"]).is_err());
        let AgentCommand::Prompt { wait, until, .. } = parse(&[
            "prompt", "worker", "hi", "--wait", "--until", "done", "--until", "blocked",
        ])
        .unwrap() else {
            panic!("unexpected command");
        };
        assert!(wait);
        assert_eq!(until, [AgentState::Done, AgentState::Blocked]);
        assert!(parse(&["wait", "worker", "--until", "finished"]).is_err());
        assert!(parse(&["rename", "worker"]).is_err());
        assert!(parse(&["rename", "worker", "other", "--clear"]).is_err());
        assert!(parse(&["rename", "worker", "--clear"]).is_ok());
        assert!(parse(&["rename", "worker", "other"]).is_ok());
        assert!(parse(&["send-keys", "worker"]).is_err());
        assert!(parse(&["send-keys", "worker", "esc", "enter"]).is_ok());
        assert!(parse(&["read", "worker", "--lines", "5"]).is_ok());
        assert!(parse(&["ls"]).is_ok());
    }

    #[test]
    fn detection_commands_parse_and_split_local_from_server() {
        let live = parse(&["explain", "worker", "--json", "--verbose"]).unwrap();
        assert!(!live.is_local() && live.needs_detection());
        let file = parse(&["explain", "--file", "screen.txt", "--agent", "claude"]).unwrap();
        assert!(file.is_local());
        assert!(parse(&["explain"]).is_err());
        assert!(parse(&["explain", "--file", "screen.txt"]).is_err());
        assert!(parse(&["explain", "--agent", "claude"]).is_err());
        assert!(parse(&["explain", "worker", "--file", "s.txt", "--agent", "claude"]).is_err());
        assert!(parse(&["manifests", "--json"]).unwrap().needs_detection());
        assert!(parse(&["reload-manifests"]).unwrap().needs_detection());
        assert!(!parse(&["ls"]).unwrap().needs_detection());
    }

    #[test]
    fn detected_record_feeds_agent_info_and_state_source() {
        use crate::detect::{DetectedState, PaneDetector, detected_record};
        let blocked = DetectedState::Blocked(Some(ProgramBlockedKind::Question));
        let mut pane = pane(PaneActivity::WaitingForInput);
        pane.program_records = detected_record("claude", blocked).into_iter().collect();
        let info = agent_info(&pane, None);
        assert_eq!(info.state, AgentState::Blocked);
        assert_eq!(info.blocked_kind, Some(ProgramBlockedKind::Question));
        assert_eq!(info.app.as_deref(), Some("claude"));

        let detector = PaneDetector::default();
        let mut detection = detector.explain(ManifestSet::builtin_shared(), false, "");
        assert_eq!(state_source(&detection), StateSource::OutputTiming);
        detection.held = blocked;
        assert_eq!(state_source(&detection), StateSource::Screen);
        detection.reported = true;
        assert_eq!(state_source(&detection), StateSource::Reported);
    }

    #[test]
    fn local_explain_reads_a_file_with_override_rules() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("screen.txt");
        std::fs::write(
            &file,
            "? for shortcuts
",
        )
        .unwrap();
        let run = |agent: &str| {
            run_local_agent_command(
                temp.path(),
                AgentCommand::Explain {
                    target: None,
                    file: Some(file.clone()),
                    agent: Some(agent.into()),
                    json: true,
                    verbose: false,
                },
            )
        };
        run("claude").unwrap();
        run("no-such-agent").unwrap();
        assert_eq!(
            override_dir(temp.path()),
            temp.path().join("agent-detection")
        );
        let missing = run_local_agent_command(
            temp.path(),
            AgentCommand::Explain {
                target: None,
                file: Some(temp.path().join("missing.txt")),
                agent: Some("claude".into()),
                json: false,
                verbose: false,
            },
        );
        assert!(missing.is_err());
    }

    #[test]
    fn report_line_has_one_format() {
        let pane: PaneId = "pane:1".parse().unwrap();
        assert_eq!(
            report_line("worker", &pane, "done", None),
            "<hl-agent from=\"worker\" pane=\"pane:1\" state=\"done\"/>"
        );
        assert_eq!(
            report_line(
                "worker",
                &pane,
                "blocked",
                Some(ProgramBlockedKind::Permission)
            ),
            "<hl-agent from=\"worker\" pane=\"pane:1\" state=\"blocked\" kind=\"permission\"/>"
        );
    }

    #[test]
    fn a_pane_named_while_it_runs_still_finishes() {
        let mut pane = Completion::default();
        assert_eq!(
            pane.observe(PaneActivity::Running, false),
            PaneActivity::Running
        );
        pane.observe(PaneActivity::Running, true);
        assert_eq!(pane.observe(PaneActivity::Idle, true), PaneActivity::Done);
    }

    #[test]
    fn completion_is_done_until_seen() {
        use PaneActivity::{Done, Idle, Running, WaitingForInput, Working};
        let mut unnamed = Completion::default();
        assert_eq!(unnamed.effective(Done), Done);
        assert_eq!(unnamed.observe(Running, false), Running);
        assert_eq!(unnamed.observe(Idle, false), Idle);
        assert_eq!(unnamed.observe(Working, false), Working);
        assert_eq!(unnamed.observe(Running, false), Running);
        assert_eq!(unnamed.observe(Idle, false), Done);
        assert_eq!(unnamed.observe(Idle, false), Done);
        assert_eq!(unnamed.revision(), 1);
        unnamed.mark_seen(false);
        assert_eq!(unnamed.effective(Idle), Idle);
        assert_eq!(unnamed.observe(WaitingForInput, false), WaitingForInput);
        assert_eq!(unnamed.observe(Idle, false), Done);
        assert_eq!(unnamed.observe(Working, false), Working);
        unnamed.mark_seen(false);
        assert_eq!(unnamed.observe(Idle, false), Done);

        let mut reported = Completion::default();
        assert_eq!(reported.observe(Done, false), Done);
        reported.mark_seen(false);
        assert_eq!(reported.observe(Done, false), Idle);
        assert_eq!(reported.observe(Idle, false), Idle);
        assert_eq!(reported.observe(Done, false), Done);
        assert_eq!(reported.observe(Idle, false), Done);
        assert_eq!(
            reported.observe(PaneActivity::Exited, false),
            PaneActivity::Exited
        );
        assert_eq!(reported.effective(Idle), Idle);

        let mut named = Completion::default();
        assert_eq!(named.observe(Running, true), Running);
        named.mark_seen(true);
        assert_eq!(named.observe(Running, true), Running);
        assert_eq!(named.observe(Idle, true), Idle);
        assert_eq!(named.observe(Running, true), Running);
        assert_eq!(named.observe(Idle, true), Done);
        named.mark_seen(false);
        assert_eq!(named.observe(Idle, true), Idle);
    }

    #[test]
    fn launch_failure_needs_the_typed_command_and_a_shell_error() {
        let cmd = "C:\\work>hermes --fast\n'hermes' is not recognized as an internal or external command,\noperable program or batch file.\n\nC:\\work>";
        assert_eq!(
            launch_failure(cmd, "hermes", "hermes --fast").as_deref(),
            Some("'hermes' is not recognized as an internal or external command,")
        );
        let bash = "$ kiro-cli\nbash: kiro-cli: command not found\n$";
        assert!(launch_failure(bash, "kiro-cli", "kiro-cli").is_some());
        let dash = "$ pi\nsh: 1: pi: not found\n$";
        assert!(launch_failure(dash, "pi", "pi").is_some());
        let missing = "$ pi\nsh: pi: No such file or directory\n";
        assert!(launch_failure(missing, "pi", "pi").is_some());

        let earlier = "bash: pi: command not found\n$ pi\nwelcome to pi\n";
        assert_eq!(launch_failure(earlier, "pi", "pi"), None);
        let other = "$ pi\nbash: git: command not found\n";
        assert_eq!(launch_failure(other, "pi", "pi"), None);
        let no_echo = "bash: pi: command not found\n";
        assert_eq!(launch_failure(no_echo, "pi", "pi"), None);
    }

    #[test]
    fn read_sources_select_rows_and_wrapping() {
        let mut parser = vt100::Parser::new(5, 20, 100);
        for index in 1..=12 {
            parser.process(format!("line {index}\r\n").as_bytes());
        }
        parser.process(b"abcdefghijklmnopqrstuvwxyz0123\r\n\x1b[31mred\x1b[0m text\r\n");
        let screen = parser.screen();

        let visible = read_screen(screen, ReadSource::Visible, None, false);
        assert_eq!(
            visible,
            "line 12\nabcdefghijklmnopqrst\nuvwxyz0123\nred text\n"
        );
        assert_eq!(
            read_screen(screen, ReadSource::Visible, Some(1), false),
            "red text\n"
        );
        let styled = read_screen(screen, ReadSource::Visible, None, true);
        assert!(styled.contains('\x1b'), "{styled:?}");
        assert!(styled.contains("red"), "{styled:?}");

        let recent = read_screen(screen, ReadSource::Recent, None, false);
        assert!(recent.starts_with("line 1\nline 2\n"), "{recent}");
        assert!(recent.ends_with("uvwxyz0123\nred text\n"), "{recent}");
        assert_eq!(
            read_screen(screen, ReadSource::Recent, Some(3), false),
            "abcdefghijklmnopqrst\nuvwxyz0123\nred text\n"
        );
        assert_eq!(
            read_screen(screen, ReadSource::RecentUnwrapped, Some(3), false),
            "line 12\nabcdefghijklmnopqrstuvwxyz0123\nred text\n"
        );

        let snapshot = snapshot_from_screen(screen);
        assert_eq!(
            read_screen(screen, ReadSource::Detection, None, true),
            format!("{snapshot}\n")
        );
        assert_eq!(
            matching_line(
                &read_screen(screen, ReadSource::RecentUnwrapped, None, false),
                "rstuvw"
            ),
            Some("abcdefghijklmnopqrstuvwxyz0123")
        );
        assert_eq!(matching_line(&recent, "rstuvw"), None);
    }

    #[test]
    fn clearing_a_name_keeps_an_entry_that_has_a_report_target() {
        let mut registry = AgentRegistry::default();
        let started = PaneId::new();
        let renamed = PaneId::new();
        let caller = PaneId::new();
        registry
            .register(
                &started,
                AgentEntry {
                    name: "worker".into(),
                    kind: Some("pi".into()),
                    report_to: Some(caller.clone()),
                    reporting: true,
                    reported: None,
                },
            )
            .unwrap();
        registry.rename(&renamed, "plain").unwrap();

        assert_eq!(registry.clear_name(&renamed).as_deref(), Some("plain"));
        assert!(registry.entry(&renamed).is_none());
        assert_eq!(registry.clear_name(&started).as_deref(), Some("worker"));
        let kept = registry.entry(&started).unwrap();
        assert_eq!(kept.visible_name(), None);
        assert_eq!(kept.report_to.as_ref(), Some(&caller));
        assert_eq!(registry.name(&started), None);
        assert_eq!(registry.pane_for_name("worker"), None);
        assert_eq!(registry.pane_for_name(""), None);
        assert_eq!(registry.clear_name(&started), None);
        assert_eq!(
            agent_info(
                &pane(PaneActivity::Idle),
                Some(kept_entry(&registry, &started))
            )
            .name,
            None
        );

        assert_eq!(registry.rename(&started, "again").unwrap(), None);
        assert_eq!(
            registry.entry(&started).unwrap().report_to.as_ref(),
            Some(&caller)
        );
        registry.clear_name(&started);
        registry
            .register(&started, AgentEntry::named("fresh".into()))
            .unwrap();
        assert_eq!(registry.entry(&started).unwrap().report_to, None);
    }

    fn kept_entry<'a>(registry: &'a AgentRegistry, pane: &PaneId) -> &'a AgentEntry {
        registry.entry(pane).unwrap()
    }

    struct FakeHost {
        service: AgentService,
        panes: Vec<(PaneInfo, bool)>,
        events: broadcast::Sender<(Arc<Event>, Frame)>,
    }

    impl AgentHost for FakeHost {
        fn agents(&self) -> &AgentService {
            &self.service
        }

        fn pane_info(&self, pane: &PaneId) -> Option<PaneInfo> {
            self.panes
                .iter()
                .find(|(info, _)| info.id == *pane)
                .map(|(info, _)| info.clone())
        }

        fn pane_infos(&self) -> Vec<PaneInfo> {
            self.panes.iter().map(|(info, _)| info.clone()).collect()
        }

        fn find_pane(self: &Arc<Self>, target: &str) -> Result<PaneInfo> {
            bail!("no pane {target}")
        }

        fn write_input(&self, _pane: &PaneId, _bytes: Bytes) -> Result<()> {
            Ok(())
        }

        fn bracketed_paste(&self, _pane: &PaneId) -> bool {
            false
        }

        fn output_quiet_for(&self, _pane: &PaneId) -> Option<Duration> {
            None
        }

        fn registration_changed(
            self: &Arc<Self>,
            _pane: &PaneId,
            _name: Option<&str>,
            _kind: Option<&str>,
        ) {
        }

        fn manifests_changed(self: &Arc<Self>) {}

        fn detection(&self, _pane: &PaneId) -> Option<PaneDetection> {
            None
        }

        fn subscribe(&self) -> broadcast::Receiver<(Arc<Event>, Frame)> {
            self.events.subscribe()
        }

        fn mark_seen(self: &Arc<Self>, _pane: &PaneId, _reset: bool) {}

        fn resumes_command(&self, pane: &PaneId) -> bool {
            self.panes
                .iter()
                .any(|(info, resumes)| info.id == *pane && *resumes)
        }

        fn read_text(
            &self,
            _pane: &PaneId,
            _source: ReadSource,
            _lines: Option<usize>,
            _ansi: bool,
        ) -> Option<String> {
            None
        }

        fn focus_pane(self: &Arc<Self>, _pane: &PaneInfo) -> Result<()> {
            Ok(())
        }

        fn emit(&self, _kind: &str, _pane: &PaneInfo, _data: serde_json::Value) {}
    }

    #[test]
    fn restore_keeps_names_only_for_running_panes_that_resume_their_command() {
        let temp = tempfile::tempdir().unwrap();
        let resumed = pane(PaneActivity::Running);
        let second = pane(PaneActivity::Running);
        let fresh_shell = pane(PaneActivity::Running);
        let mut exited = pane(PaneActivity::Exited);
        exited.status = PaneStatus::Exited(0);
        let gone = PaneId::new();
        let stored = vec![
            StoredAgent {
                pane: resumed.id.clone(),
                name: "keeper".into(),
                kind: Some("claude".into()),
                report_to: Some(gone.clone()),
            },
            StoredAgent {
                pane: second.id.clone(),
                name: "keeper".into(),
                kind: None,
                report_to: None,
            },
            StoredAgent {
                pane: fresh_shell.id.clone(),
                name: "fresh".into(),
                kind: Some("pi".into()),
                report_to: Some(resumed.id.clone()),
            },
            StoredAgent {
                pane: exited.id.clone(),
                name: "exited".into(),
                kind: None,
                report_to: None,
            },
            StoredAgent {
                pane: gone,
                name: "gone".into(),
                kind: None,
                report_to: None,
            },
        ];
        std::fs::write(
            temp.path().join(AGENT_STORE_FILE),
            serde_json::to_string(&stored).unwrap(),
        )
        .unwrap();
        let host = Arc::new(FakeHost {
            service: AgentService::new(temp.path()),
            panes: vec![
                (resumed.clone(), true),
                (second.clone(), true),
                (fresh_shell.clone(), false),
                (exited.clone(), true),
            ],
            events: broadcast::channel(1).0,
        });

        restore(&host);

        let registry = host.service.registry.lock().unwrap();
        let kept = registry.entry(&resumed.id).unwrap();
        assert_eq!(kept.name, "keeper");
        assert_eq!(kept.kind.as_deref(), Some("claude"));
        assert_eq!(kept.report_to, None);
        assert!(kept.reporting);
        for dropped in [&second, &fresh_shell, &exited] {
            assert!(registry.entry(&dropped.id).is_none());
        }
        drop(registry);
        let written: Vec<StoredAgent> = serde_json::from_str(
            &std::fs::read_to_string(temp.path().join(AGENT_STORE_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].pane, resumed.id);

        host.service.freeze();
        host.service.registry.lock().unwrap().remove(&resumed.id);
        sync_registration(&host, &resumed.id);
        let frozen: Vec<StoredAgent> = serde_json::from_str(
            &std::fs::read_to_string(temp.path().join(AGENT_STORE_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(frozen, written);
    }

    #[test]
    fn new_agent_arguments_parse() {
        assert!(matches!(
            parse(&["focus", "worker"]),
            Ok(AgentCommand::Focus { target }) if target == "worker"
        ));
        assert!(matches!(
            parse(&["read", "worker"]),
            Ok(AgentCommand::Read {
                source: ReadSource::Recent,
                lines: None,
                format: ReadFormat::Text,
                ..
            })
        ));
        assert!(matches!(
            parse(&[
                "read",
                "worker",
                "--source",
                "recent-unwrapped",
                "--lines",
                "120",
                "--format",
                "ansi"
            ]),
            Ok(AgentCommand::Read {
                source: ReadSource::RecentUnwrapped,
                lines: Some(120),
                format: ReadFormat::Ansi,
                ..
            })
        ));
        for source in ["visible", "detection"] {
            assert!(parse(&["read", "worker", "--source", source]).is_ok());
        }
        assert!(parse(&["read", "worker", "--source", "scrollback"]).is_err());
        assert_eq!(
            serde_json::to_string(&ReadSource::RecentUnwrapped).unwrap(),
            "\"recent-unwrapped\""
        );

        let start = ["start", "worker", "--kind", "pi", "--pane", "p1"];
        assert!(matches!(
            parse(&[start.as_slice(), &["--no-report"]].concat()),
            Ok(AgentCommand::Start {
                no_report: true,
                report_to: None,
                ..
            })
        ));
        assert!(matches!(
            parse(&start),
            Ok(AgentCommand::Start {
                no_report: false,
                ..
            })
        ));
        assert!(
            parse(&[start.as_slice(), &["--no-report", "--report-to", "p2"]].concat()).is_err()
        );

        assert!(matches!(
            parse(&["skill"]),
            Ok(AgentCommand::Skill {
                install: None,
                force: false
            })
        ));
        assert!(parse(&["skill", "--force"]).is_err());
        let skill = parse(&["skill", "--install", "skills", "--force"]).unwrap();
        assert!(skill.is_local());
        assert!(!skill.needs_v2());
        assert!(parse(&["focus", "worker"]).unwrap().needs_v2());
        assert!(parse(&["read", "worker"]).unwrap().needs_v2());
        assert!(!parse(&["get", "worker"]).unwrap().needs_v2());
    }

    #[derive(Debug, clap::Parser)]
    struct MuxCli {
        #[command(subcommand)]
        command: crate::cli::MuxCommand,
    }

    fn parse_mux(args: &[String]) -> Result<crate::cli::MuxCommand, clap::Error> {
        use clap::Parser as _;
        MuxCli::try_parse_from(std::iter::once("mux".to_owned()).chain(args.iter().cloned()))
            .map(|cli| cli.command)
    }

    fn shell_words(line: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut word = String::new();
        let mut quoted = false;
        let mut started = false;
        for ch in line.chars() {
            match ch {
                '"' => {
                    quoted = !quoted;
                    started = true;
                }
                ch if ch.is_whitespace() && !quoted => {
                    if started {
                        words.push(std::mem::take(&mut word));
                        started = false;
                    }
                }
                ch => {
                    word.push(ch);
                    started = true;
                }
            }
        }
        assert!(!quoted, "unbalanced quote in {line}");
        if started {
            words.push(word);
        }
        words
    }

    fn skill_commands() -> Vec<Vec<String>> {
        let mut commands = Vec::new();
        let mut fenced = false;
        for line in SKILL.lines() {
            if line.starts_with("```") {
                fenced = !fenced;
                continue;
            }
            if !fenced || !line.starts_with("hyperlattice ") {
                continue;
            }
            let mut words = shell_words(line);
            words.remove(0);
            if words.first().is_some_and(|word| word == "--machine") {
                words.drain(..2);
            }
            assert_eq!(words.remove(0), "mux", "{line}");
            commands.push(words);
        }
        assert!(!fenced, "unclosed fence in the skill file");
        commands
    }

    #[test]
    fn pane_helper_arguments_parse() {
        use crate::cli::{MuxCommand, PaneCommand};
        let words = |line: &str| shell_words(line);
        assert!(matches!(
            parse_mux(&words("pane send-text p1 \"two words\"")),
            Ok(MuxCommand::Pane {
                command: PaneCommand::SendText { pane, text }
            }) if pane == "p1" && text == "two words"
        ));
        assert!(matches!(
            parse_mux(&words("pane run p1 \"cargo test\"")),
            Ok(MuxCommand::Pane {
                command: PaneCommand::Run { pane, command }
            }) if pane == "p1" && command == "cargo test"
        ));
        assert!(matches!(
            parse_mux(&words(
                "pane wait-output p1 --match ready --lines 20 --timeout 500"
            )),
            Ok(MuxCommand::Pane {
                command: PaneCommand::WaitOutput {
                    lines: Some(20),
                    timeout: Some(500),
                    ..
                }
            })
        ));
        assert!(parse_mux(&words("pane wait-output p1")).is_err());
        assert!(parse_mux(&words("pane wait-output p1 --regex a.*b")).is_err());
    }

    #[test]
    fn every_skill_command_parses_with_the_real_cli() {
        use crate::cli::MuxCommand;
        let commands = skill_commands();
        assert!(commands.len() >= 20, "{}", commands.len());
        let mut agent_subcommands = std::collections::BTreeSet::new();
        let mut pane_subcommands = std::collections::BTreeSet::new();
        for words in &commands {
            let parsed = parse_mux(words)
                .unwrap_or_else(|error| panic!("hyperlattice mux {}: {error}", words.join(" ")));
            match parsed {
                MuxCommand::Agent { .. } => {
                    agent_subcommands.insert(words[1].clone());
                }
                MuxCommand::Pane { .. } => {
                    pane_subcommands.insert(words[1].clone());
                }
                _ => {}
            }
        }
        for expected in [
            "start",
            "prompt",
            "wait",
            "read",
            "focus",
            "send-keys",
            "list",
            "get",
            "rename",
        ] {
            assert!(agent_subcommands.contains(expected), "{expected}");
        }
        for expected in ["run", "wait-output", "send-text", "close"] {
            assert!(pane_subcommands.contains(expected), "{expected}");
        }
        assert!(commands.iter().any(|words| words[0] == "split"));
        assert!(
            SKILL
                .lines()
                .any(|line| line.starts_with("hyperlattice --machine "))
        );
    }

    #[test]
    fn skill_file_names_every_error_code_and_kind() {
        let mut lines = SKILL.lines();
        assert_eq!(lines.next(), Some("---"));
        assert_eq!(lines.next(), Some("name: hyperlattice-mux"));
        assert!(lines.next().unwrap().starts_with("description: "));
        assert_eq!(lines.next(), Some("---"));
        for code in [
            ERR_NOT_FOUND,
            ERR_NAME_TAKEN,
            ERR_NAME_INVALID,
            ERR_KIND_UNKNOWN,
            ERR_KEY_INVALID,
            ERR_PANE_BUSY,
            ERR_NOT_READY,
            ERR_BLOCKED,
            ERR_PROMPT_STALLED,
            ERR_EXITED,
            ERR_TIMEOUT,
            ERR_INVALID_REQUEST,
            ERR_PANE_NOT_FOUND,
        ] {
            assert!(SKILL.contains(&format!("`{code}`")), "{code}");
        }
        let kinds: Vec<_> = AGENT_KINDS.iter().map(|entry| entry.kind).collect();
        let listed = SKILL.replace("\r\n", " ").replace('\n', " ");
        assert!(listed.contains(&format!("Kinds: {}.", kinds.join(", "))));
        assert!(SKILL.contains(&report_line(
            "helper",
            &"pane:7c2e10...".parse().unwrap(),
            "done",
            None
        )));
        assert!(SKILL.contains(REPORT_PANE_ENV));
    }

    #[test]
    fn skill_install_refuses_to_replace_a_different_file() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("skills");
        let path = install_skill(&dir, false).unwrap();
        assert_eq!(path, dir.join("hyperlattice-mux").join("SKILL.md"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL);
        install_skill(&dir, false).unwrap();

        std::fs::write(&path, "edited").unwrap();
        let refused = install_skill(&dir, false).unwrap_err().to_string();
        assert!(refused.contains("--force"), "{refused}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "edited");
        install_skill(&dir, true).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SKILL);
    }
}

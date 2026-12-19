use crate::EngineHandle;
use crate::accounts::{self, Failure, Profiles, Reading};
use crate::agent::{
    self, AgentCommand, AgentHandle, Connector, ForkLaunch, LaunchSpec, SessionControl,
    SessionNotice,
};
use crate::history::{self, AccountRef, Found, Source, Stores};
use crate::{acp, codex_app, spend};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hl_core::{
    AccountId, AccountSlot, Capabilities, EngineCommand, EngineEvent, HistoryCursor,
    HistorySearchHit, LoginMethod, McpServerStatus, McpState, ModeInfo, ModelInfo, NativeLaunch,
    Notice, NoticeLevel, Project, ProjectId, PromptCommand, ProviderId, RevertScope, ReviewTarget,
    SessionConfig, SessionGoal, SessionId, SessionMeta, SessionSetting, SessionStatus,
    SlashCommand, Snapshot, TokenSpend, TurnQueueChange, TurnQueueEntry, TurnQueueId,
    TurnQueueKind, UsageState,
};
use hl_core::{AgentEvent, ToolContent, ToolStatus};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt as _;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, interval_at};

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const HANDOFF_INBOX_INTERVAL: Duration = Duration::from_secs(1);
const USAGE_RESUME_INTERVAL: Duration = Duration::from_secs(30);
const USAGE_RESUME_FILE: &str = "usage-resume.json";
const DRAFT_TITLE: &str = "New chat";
const OWNERS_FILE: &str = "session-owners.toml";
const CLEARED_DIR: &str = "cleared-native";
const OPTIONS_FILE: &str = "agent-options.json";
const ARCHIVED_FILE: &str = "archived-sessions.json";
const MAX_PROJECT_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_WORKTREE_SETUP_LOG_BYTES: usize = 1024 * 1024;
#[cfg(unix)]
const WORKTREE_SETUP_STOP_GRACE: Duration = Duration::from_millis(200);
const DEVIN_BACKUP: &str = "credentials.hyperlattice-backup.toml";
const DEVIN_SWAP_OWNER: &str = "credentials.hyperlattice-signing-in";

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedOptions {
    account: AccountId,
    models: Vec<ModelInfo>,
    modes: Vec<ModeInfo>,
    efforts: Vec<String>,
}

fn load_options(data: &Path, capabilities: &mut HashMap<AccountId, Capabilities>) {
    let Some(saved) = std::fs::read_to_string(data.join(OPTIONS_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<SavedOptions>>(&text).ok())
    else {
        return;
    };
    for options in saved {
        let Some(caps) = capabilities.get_mut(&options.account) else {
            continue;
        };
        if !options.models.is_empty() {
            caps.models = options.models;
        }
        if !options.modes.is_empty() {
            caps.modes = options.modes;
        }
        if !options.efforts.is_empty() {
            caps.efforts = options.efforts;
        }
    }
}

const SESSION_CONFIGS_FILE: &str = "session-configs.json";

type SessionConfigKey = (ProviderId, String);
type SessionConfigStore = BTreeMap<SessionConfigKey, SessionConfig>;

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredSessionConfigs {
    version: u32,
    sessions: Vec<StoredSessionConfig>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredSessionConfig {
    provider: ProviderId,
    native: String,
    config: SessionConfig,
}

fn load_session_configs(data: &Path) -> SessionConfigStore {
    let Ok(text) = std::fs::read_to_string(data.join(SESSION_CONFIGS_FILE)) else {
        return SessionConfigStore::new();
    };
    let Ok(stored) = serde_json::from_str::<StoredSessionConfigs>(&text) else {
        return SessionConfigStore::new();
    };
    if stored.version != 1 {
        return SessionConfigStore::new();
    }
    stored
        .sessions
        .into_iter()
        .filter(|entry| entry.config != SessionConfig::default())
        .map(|entry| ((entry.provider, entry.native), entry.config))
        .collect()
}

fn save_session_configs(data: &Path, configs: &SessionConfigStore) -> std::io::Result<()> {
    let stored = StoredSessionConfigs {
        version: 1,
        sessions: configs
            .iter()
            .map(|((provider, native), config)| StoredSessionConfig {
                provider: *provider,
                native: native.clone(),
                config: config.clone(),
            })
            .collect(),
    };
    let text = serde_json::to_string_pretty(&stored).map_err(std::io::Error::other)?;
    write_atomic(&data.join(SESSION_CONFIGS_FILE), &text)
}

fn lock_archived(data: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(data)?;
    #[cfg(unix)]
    {
        let file = std::fs::File::open(data)?;
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
            .map_err(std::io::Error::from)?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(data.join(".archived.lock"))?;
        file.lock()?;
        Ok(file)
    }
}

#[derive(Clone, Debug, Default)]
struct ArchivedSessions {
    order: Vec<String>,
    set: BTreeSet<String>,
}

impl ArchivedSessions {
    fn from_ordered(ids: Vec<String>) -> Self {
        let mut archived = Self::default();
        for id in ids {
            archived.insert(id);
        }
        archived
    }

    fn insert(&mut self, id: String) -> bool {
        if self.set.insert(id.clone()) {
            self.order.push(id);
            true
        } else {
            false
        }
    }

    fn remove(&mut self, id: &str) -> bool {
        if self.set.remove(id) {
            self.order.retain(|known| known != id);
            true
        } else {
            false
        }
    }

    fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }
}

fn read_archived(data: &Path) -> std::io::Result<ArchivedSessions> {
    match std::fs::read_to_string(data.join(ARCHIVED_FILE)) {
        Ok(text) => serde_json::from_str::<Vec<String>>(&text)
            .map(ArchivedSessions::from_ordered)
            .map_err(std::io::Error::other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(ArchivedSessions::default())
        }
        Err(error) => Err(error),
    }
}

fn load_archived(data: &Path) -> ArchivedSessions {
    read_archived(data).unwrap_or_default()
}

fn lock_usage_resumes(data: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(data)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(data.join(".usage-resume.lock"))?;
    #[cfg(unix)]
    {
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
            .map_err(std::io::Error::from)?;
    }
    #[cfg(not(unix))]
    {
        file.lock()?;
    }
    Ok(file)
}

fn read_usage_resumes(data: &Path) -> std::io::Result<Vec<(SessionId, DateTime<Utc>)>> {
    match std::fs::read_to_string(data.join(USAGE_RESUME_FILE)) {
        Ok(text) => serde_json::from_str(&text).map_err(std::io::Error::other),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn write_usage_resumes(
    data: &Path,
    mut resumes: Vec<(SessionId, DateTime<Utc>)>,
) -> std::io::Result<()> {
    resumes.sort();
    let text = serde_json::to_string_pretty(&resumes).map_err(std::io::Error::other)?;
    write_atomic(&data.join(USAGE_RESUME_FILE), &text)
}

fn load_usage_resumes(data: &Path) -> Vec<(SessionId, DateTime<Utc>)> {
    read_usage_resumes(data).unwrap_or_default()
}

fn update_usage_resumes(
    data: &Path,
    remove: &HashSet<SessionId>,
    upsert: Option<(SessionId, DateTime<Utc>)>,
) {
    let result: std::io::Result<()> = (|| {
        let _lock = lock_usage_resumes(data)?;
        let mut resumes = read_usage_resumes(data)?;
        let before = resumes.len();
        resumes.retain(|(session, _)| {
            !remove.contains(session)
                && upsert
                    .as_ref()
                    .is_none_or(|(upserted, _)| *session != *upserted)
        });
        let has_upsert = upsert.is_some();
        if let Some(upserted) = upsert {
            resumes.push(upserted);
        }
        if resumes.len() == before && !has_upsert {
            return Ok(());
        }
        write_usage_resumes(data, resumes)
    })();
    let _ = result;
}

pub struct LiveOptions {
    pub data: PathBuf,
    pub adopt: bool,
    pub workspace: Option<PathBuf>,
    pub scan_history: bool,
    pub startup_usage: bool,
    pub startup_spend: bool,
}

pub fn spawn(options: LiveOptions) -> EngineHandle {
    spawn_with(options, agent::process_connector())
}

pub fn spawn_headless(options: LiveOptions) -> (EngineHandle, mpsc::UnboundedReceiver<()>) {
    spawn_inner(options, agent::process_connector(), true)
}

fn spawn_with(options: LiveOptions, connector: Connector) -> EngineHandle {
    spawn_inner(options, connector, false).0
}

fn spawn_inner(
    options: LiveOptions,
    connector: Connector,
    wait_for_worktree_setup: bool,
) -> (EngineHandle, mpsc::UnboundedReceiver<()>) {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (outbox, events) = mpsc::unbounded_channel();
    let (shutdown_finished, shutdown) = mpsc::unbounded_channel();
    tokio::spawn(run(
        options,
        connector,
        inbox,
        outbox,
        shutdown_finished,
        wait_for_worktree_setup,
    ));
    (EngineHandle { commands, events }, shutdown)
}

#[derive(Default)]
struct AccountState {
    current: Option<(Reading, DateTime<Utc>)>,
    pending: Option<u64>,
}

struct Entry {
    meta: SessionMeta,
    account: AccountId,
    native: Option<String>,
    source: Option<Source>,
    fork: Option<ForkLaunch>,
    history_cutoff: Option<usize>,
}

struct QueuedWork {
    id: TurnQueueId,
    control: SessionControl,
    attachment_revision: u32,
}

struct HandoffState {
    id: String,
    transcript: PathBuf,
    context: Option<String>,
}

enum Pending {
    Session {
        session: SessionId,
        started: DateTime<Utc>,
    },
    Login {
        account: AccountId,
        swap: Option<Swap>,
    },
}

struct Swap {
    cli: PathBuf,
    backup: PathBuf,
    owner: PathBuf,
    target: PathBuf,
}

enum Job {
    Reading(AccountId, u64, Result<Reading, Failure>),
    Login(AccountId, bool, Result<(), &'static str>),
    History(SessionId, u64, Result<history::HistoryPage, String>, bool),
    HistoryCursorWarm(SessionId, u64, Result<Option<history::HistoryPage>, String>),
    HistoryBatchComplete,
    HistoryCounts(Vec<(SessionId, Result<usize, String>)>),
    PromptCommands(SessionId, Vec<PromptCommand>),
    SwitchAccountContext {
        ticket: u64,
        context: Option<String>,
    },
    Rescan {
        found: Vec<Found>,
        after: Option<(SessionId, DateTime<Utc>)>,
    },
    Spend(Vec<(AccountId, TokenSpend)>),
    Search {
        query: String,
        index: Box<history::search::SearchIndex>,
        hits: Vec<HistorySearchHit>,
    },
    WorktreeSetup {
        session: SessionId,
        result: Result<(), String>,
    },
}

#[derive(Clone)]
struct WorktreeSetupScript {
    name: String,
    command: String,
    concurrent: bool,
    timeout: Option<Duration>,
    project_root: PathBuf,
}

struct WorktreeSetupState {
    name: String,
    concurrent: bool,
    cancel: tokio::sync::watch::Sender<bool>,
    cancelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumeContextOrigin {
    MachineHandoff,
    AccountSwitch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResumeContext {
    origin: ResumeContextOrigin,
    transcript: String,
}

impl ResumeContext {
    fn machine_handoff(transcript: String) -> Self {
        Self {
            origin: ResumeContextOrigin::MachineHandoff,
            transcript,
        }
    }

    fn account_switch(transcript: String) -> Self {
        Self {
            origin: ResumeContextOrigin::AccountSwitch,
            transcript,
        }
    }
}

enum PendingSwitchControl {
    DispatchOrQueue(TurnQueueId, SessionControl),
    QueuePrompt(TurnQueueId, SessionControl),
    Dispatch(SessionControl),
}

struct PendingSwitchContext {
    ticket: u64,
    controls: VecDeque<PendingSwitchControl>,
}

impl PendingSwitchContext {
    fn new(ticket: u64) -> Self {
        Self {
            ticket,
            controls: VecDeque::new(),
        }
    }
}

struct PendingRevert {
    thread_id: String,
    turn: usize,
}

const MAX_INLINE_JOURNAL_CATCHUP_BYTES: u64 = 1024 * 1024;

struct Xxh3Writer(u64);

impl std::io::Write for Xxh3Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = xxhash_rust::xxh3::xxh3_64_with_seed(bytes, self.0);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn history_tail_fingerprint(events: &[AgentEvent]) -> u64 {
    let mut hash = xxhash_rust::xxh3::xxh3_64(b"hyperlattice-history-tail-v1");
    for event in events {
        let mut writer = Xxh3Writer(hash);
        if bincode::serialize_into(&mut writer, event).is_ok() {
            hash = writer.0;
        }
    }
    hash
}

struct HistoryLoadOptions {
    truncate_turn: Option<usize>,
    query: Option<String>,
    cache_events: bool,
    tool_content: bool,
    prompt_commands: bool,
    complete: bool,
    after: Option<HistoryCursor>,
    limit: u32,
    before: Option<(u64, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ArchiveOrderEntry {
    Native(String),
    Session(SessionId),
}

struct Live {
    data: PathBuf,
    profiles: Profiles,
    usage: HashMap<AccountId, AccountState>,
    capabilities: HashMap<AccountId, Capabilities>,
    sessions: HashMap<SessionId, Entry>,
    handoffs: HashMap<SessionId, HandoffState>,
    configs: HashMap<SessionId, SessionConfig>,
    stored_configs: SessionConfigStore,
    goals: HashMap<SessionId, SessionGoal>,
    projects: HashMap<ProjectId, Project>,
    owners: BTreeMap<String, String>,
    archived: ArchivedSessions,
    archive_order_runtime: Vec<ArchiveOrderEntry>,
    launches: HashMap<u64, Pending>,
    agents: HashMap<SessionId, AgentHandle>,
    active_turns: HashSet<SessionId>,
    worktree_setups: HashMap<SessionId, WorktreeSetupState>,
    pending_replacements: HashMap<SessionId, (Found, DateTime<Utc>)>,
    turn_queues: HashMap<SessionId, VecDeque<QueuedWork>>,
    history_generation: HashMap<SessionId, u64>,
    cursor_warm_pending: HashMap<SessionId, u64>,
    cursor_warming: HashSet<SessionId>,
    history_tail_fingerprints: HashMap<SessionId, u64>,
    cleared_native: HashSet<String>,
    steered: HashSet<SessionId>,
    reverting: HashMap<SessionId, PendingRevert>,
    superseded: HashMap<(AccountId, String), SessionId>,
    resume_contexts: HashMap<SessionId, ResumeContext>,
    pending_switch_contexts: HashMap<SessionId, PendingSwitchContext>,
    agent_notices: mpsc::UnboundedSender<SessionNotice>,
    connector: Connector,
    ledger: std::sync::Arc<std::sync::Mutex<spend::Ledger>>,
    spend: HashMap<AccountId, TokenSpend>,
    search_index: history::search::SearchIndex,
    tasks: JoinSet<Job>,
    next_ticket: u64,
    signing_in: Option<AccountId>,
    events: mpsc::UnboundedSender<EngineEvent>,
}

const HANDOFF_PROMPT_PREFIX: &str = "This chat was handed off from another machine. Use the compact transcript below as prior conversation context; do not repeat it unless asked.\n\n";
const HANDOFF_PROMPT_MARKER: &str = "\n\n---\n\nUser's first prompt after handoff:\n";

fn prompt_with_handoff_context(context: &str, prompt: String) -> String {
    format!("{HANDOFF_PROMPT_PREFIX}{context}{HANDOFF_PROMPT_MARKER}{prompt}")
}

fn unwrap_handoff_prompt(text: &str) -> Option<&str> {
    text.strip_prefix(HANDOFF_PROMPT_PREFIX)?;
    text.split_once(HANDOFF_PROMPT_MARKER)
        .map(|(_, prompt)| prompt)
}

fn prompt_with_account_switch_context(context: &str, prompt: String) -> String {
    format!(
        "This chat was switched from another account or provider in the same workspace. Use the compact transcript below as prior conversation context; do not repeat it unless asked.\n\n{context}\n\n---\n\nUser's next prompt:\n{prompt}"
    )
}

fn prompt_with_resume_context(context: &ResumeContext, prompt: String) -> String {
    match context.origin {
        ResumeContextOrigin::MachineHandoff => {
            prompt_with_handoff_context(&context.transcript, prompt)
        }
        ResumeContextOrigin::AccountSwitch => {
            prompt_with_account_switch_context(&context.transcript, prompt)
        }
    }
}

const HANDOFF_CONTEXT_CHARS: usize = 12_000;
const HANDOFF_HEAD_CHARS: usize = 2_000;
const HANDOFF_TAIL_CHARS: usize = HANDOFF_CONTEXT_CHARS - 2_500;
const MAX_HANDOFF_MESSAGE_CHARS: usize = 3_000;
const MAX_HANDOFF_SIGNAL_CHARS: usize = 300;

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn tail_chars(text: &str, limit: usize) -> String {
    let chars = text.chars().count();
    text.chars().skip(chars.saturating_sub(limit)).collect()
}

fn is_base64_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'_' | b'-')
}

fn sanitize_context_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_HANDOFF_MESSAGE_CHARS * 2));
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"data:") {
            let scan_end = (i + 128).min(bytes.len());
            if let Some(rel) = bytes[i..scan_end]
                .windows(b";base64,".len())
                .position(|window| window == b";base64,")
                && !bytes[i..i + rel].iter().any(u8::is_ascii_whitespace)
            {
                let payload_start = i + rel + ";base64,".len();
                let mut payload_end = payload_start;
                let mut base64_chars = 0usize;
                while payload_end < bytes.len() && is_base64_char(bytes[payload_end]) {
                    payload_end += 1;
                    base64_chars += 1;
                }
                loop {
                    let mut next_line = payload_end;
                    if bytes.get(next_line) == Some(&b'\r') {
                        next_line += 1;
                    }
                    if bytes.get(next_line) == Some(&b'\n') {
                        next_line += 1;
                    } else {
                        break;
                    }
                    let mut line_end = next_line;
                    while line_end < bytes.len() && !matches!(bytes[line_end], b'\r' | b'\n') {
                        line_end += 1;
                    }
                    let line = &bytes[next_line..line_end];
                    let is_continuation = !line.is_empty()
                        && line.iter().all(|&b| is_base64_char(b))
                        && (line.len() >= 32
                            || line.ends_with(b"=")
                            || (line.len() >= 4 && line.iter().any(|&b| matches!(b, b'+' | b'/'))));
                    if !is_continuation {
                        break;
                    }
                    payload_end = line_end;
                    base64_chars += line.len();
                }
                if base64_chars >= 64 {
                    out.push_str("[binary attachment omitted]");
                    i = payload_end;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
        match ch {
            '\r' => {
                if bytes.get(i) != Some(&b'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn is_secret_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn is_env_key_char(byte: u8) -> bool {
    byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
}

fn is_secret_env_key(key: &str) -> bool {
    const SUFFIXES: &[&str] = &[
        "_KEY",
        "_TOKEN",
        "_SECRET",
        "_PASSWORD",
        "_PASSWD",
        "_CREDENTIAL",
        "_CREDENTIALS",
    ];
    matches!(key, "API_KEY" | "APIKEY" | "TOKEN" | "SECRET" | "PASSWORD")
        || SUFFIXES.iter().any(|suffix| key.ends_with(suffix))
}

fn looks_like_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.starts_with('$')
        || value.starts_with('<')
        || value.starts_with('{')
        || value.starts_with("[REDACTED")
        || lower.starts_with("your_")
        || lower.starts_with("example")
        || lower.starts_with("placeholder")
        || lower.starts_with("changeme")
}

fn redact_pem_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(begin_idx) = rest.find("-----BEGIN ") {
        let after_begin = &rest[begin_idx..];
        let Some(header_end_rel) = after_begin.find("-----") else {
            break;
        };
        let header_end = begin_idx + header_end_rel;
        let Some(close_rel) = rest[header_end + 5..].find("-----") else {
            break;
        };
        let header_close = header_end + 5 + close_rel + 5;
        let header = &rest[begin_idx..header_close];
        if !header.contains("PRIVATE KEY") {
            out.push_str(&rest[..header_close]);
            rest = &rest[header_close..];
            continue;
        }
        out.push_str(&rest[..begin_idx]);
        out.push_str("[REDACTED PRIVATE KEY]");
        if let Some(end_rel) = rest[header_close..].find("-----END ") {
            let end_start = header_close + end_rel;
            if let Some(end_close_rel) = rest[end_start + 9..].find("-----") {
                rest = &rest[end_start + 9 + end_close_rel + 5..];
                continue;
            }
        }
        return out;
    }
    out.push_str(rest);
    out
}

fn redact_secrets(text: &str) -> String {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-ant-", 16),
        ("sk-proj-", 16),
        ("sk-", 20),
        ("github_pat_", 16),
        ("ghp_", 16),
        ("gho_", 16),
        ("ghu_", 16),
        ("ghs_", 16),
        ("ghr_", 16),
        ("xoxb-", 16),
        ("xoxp-", 16),
        ("xoxa-", 16),
        ("xoxr-", 16),
        ("xoxs-", 16),
        ("glpat-", 16),
        ("npm_", 16),
        ("AIza", 30),
        ("key_cursor_", 12),
    ];

    let text = redact_pem_blocks(text);
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;

    while i < bytes.len() {
        let prev_is_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');

        if !prev_is_word
            && bytes[i..].len() >= 7
            && bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ")
        {
            let mut token_start = i + 7;
            while token_start < bytes.len() && bytes[token_start] == b' ' {
                token_start += 1;
            }
            let mut token_end = token_start;
            while token_end < bytes.len() && is_secret_token_char(bytes[token_end]) {
                token_end += 1;
            }
            if token_end.saturating_sub(token_start) >= 20 {
                out.push_str(&text[i..token_start]);
                out.push_str("[REDACTED]");
                i = token_end;
                continue;
            }
        }

        if !prev_is_word && bytes[i..].starts_with(b"AKIA") && bytes[i..].len() >= 20 {
            let key_end = i + 20;
            let body_ok = bytes[i + 4..key_end]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
            let next_is_word = bytes
                .get(key_end)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
            if body_ok && !next_is_word {
                out.push_str("[REDACTED]");
                i = key_end;
                continue;
            }
        }

        if !prev_is_word {
            let mut matched = None;
            for &(prefix, min_rest) in PREFIXES {
                if bytes[i..].starts_with(prefix.as_bytes()) {
                    let mut end = i + prefix.len();
                    while end < bytes.len() && is_secret_token_char(bytes[end]) {
                        end += 1;
                    }
                    if end - (i + prefix.len()) >= min_rest {
                        matched = Some(end);
                        break;
                    }
                }
            }
            if let Some(end) = matched {
                out.push_str("[REDACTED]");
                i = end;
                continue;
            }
        }

        let quoted_key = matches!(bytes[i], b'"' | b'\'');
        if quoted_key || (!prev_is_word && bytes[i].is_ascii_uppercase()) {
            let (key_start, key_end, after_key) = if quoted_key {
                let quote = bytes[i];
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-'))
                {
                    end += 1;
                }
                if bytes.get(end) == Some(&quote) {
                    (start, end, end + 1)
                } else {
                    (start, start, start)
                }
            } else {
                let mut end = i;
                while end < bytes.len() && is_env_key_char(bytes[end]) {
                    end += 1;
                }
                (i, end, end)
            };
            let key = &text[key_start..key_end];
            let key_matches = key.len() >= 5
                && if quoted_key {
                    let normalized = key.to_ascii_uppercase().replace('-', "_");
                    is_secret_env_key(&normalized)
                } else {
                    is_secret_env_key(key)
                };
            if key_matches {
                let mut sep = after_key;
                while sep < bytes.len() && bytes[sep] == b' ' {
                    sep += 1;
                }
                if bytes.get(sep).is_some_and(|b| matches!(*b, b'=' | b':')) {
                    let mut val_start = sep + 1;
                    while val_start < bytes.len() && bytes[val_start] == b' ' {
                        val_start += 1;
                    }
                    let quote = bytes
                        .get(val_start)
                        .copied()
                        .filter(|b| matches!(*b, b'"' | b'\''));
                    if quote.is_some() {
                        val_start += 1;
                    }
                    let mut val_end = val_start;
                    while val_end < bytes.len()
                        && !bytes[val_end].is_ascii_whitespace()
                        && quote.is_none_or(|q| bytes[val_end] != q)
                        && !matches!(bytes[val_end], b',' | b';' | b')' | b']' | b'}')
                    {
                        val_end += 1;
                    }
                    let value = &text[val_start..val_end];
                    let has_entropy = value.bytes().any(|b| {
                        b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'+' | b'/' | b'.')
                    });
                    if value.len() >= 12 && has_entropy && !looks_like_placeholder(value) {
                        out.push_str(&text[i..val_start]);
                        out.push_str("[REDACTED]");
                        i = val_end;
                        continue;
                    }
                }
            }
        }

        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn bound_entry_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    if max_chars <= 400 {
        let mut head = truncate_chars(text, max_chars);
        head.push_str(" …");
        return head;
    }
    let half = max_chars / 2;
    let head = truncate_chars(text, half);
    let tail = tail_chars(text, half);
    let omitted = total.saturating_sub(head.chars().count() + tail.chars().count());
    format!("{head}\n[...{omitted} characters omitted...]\n{tail}")
}

fn prepare_context_field(text: &str, max_chars: usize) -> Option<String> {
    let cleaned = sanitize_context_text(text);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = redact_secrets(trimmed);
    Some(bound_entry_chars(&redacted, max_chars))
}

fn compact_handoff_context(events: &[AgentEvent]) -> Option<String> {
    let mut text = String::new();
    let mut assistant = String::new();
    let mut last_changed_file: Option<String> = None;

    let flush_assistant =
        |text: &mut String, assistant: &mut String, last_changed_file: &mut Option<String>| {
            if let Some(answer) = prepare_context_field(assistant, MAX_HANDOFF_MESSAGE_CHARS) {
                text.push_str("Assistant: ");
                text.push_str(&answer);
                text.push('\n');
                *last_changed_file = None;
            }
            assistant.clear();
        };
    let push_changed_file =
        |text: &mut String, last_changed_file: &mut Option<String>, path: &Path| {
            if let Some(display) =
                prepare_context_field(&path.display().to_string(), MAX_HANDOFF_SIGNAL_CHARS)
                && last_changed_file.as_deref() != Some(display.as_str())
            {
                text.push_str("File changed: ");
                text.push_str(&display);
                text.push('\n');
                *last_changed_file = Some(display);
            }
        };

    for event in events {
        match event {
            AgentEvent::UserMessage(message) => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                if let Some(message) = prepare_context_field(message, MAX_HANDOFF_MESSAGE_CHARS) {
                    text.push_str("User: ");
                    text.push_str(&message);
                    text.push('\n');
                    last_changed_file = None;
                }
            }
            AgentEvent::TextItemStarted | AgentEvent::TurnEnded(_) => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
            }
            AgentEvent::TextDelta(delta) => assistant.push_str(delta),
            AgentEvent::ToolCall(tool) => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                if let Some(title) = prepare_context_field(&tool.title, MAX_HANDOFF_SIGNAL_CHARS) {
                    if tool.status == ToolStatus::Failed {
                        text.push_str("Tool (failed): ");
                    } else {
                        text.push_str("Tool: ");
                    }
                    text.push_str(&title);
                    text.push('\n');
                    last_changed_file = None;
                }
                for item in &tool.content {
                    match item {
                        ToolContent::Diff(diff) => {
                            push_changed_file(&mut text, &mut last_changed_file, &diff.path);
                        }
                        ToolContent::Terminal(terminal)
                            if terminal.exit_code.is_some_and(|code| code != 0) =>
                        {
                            if let Some(cmd) =
                                prepare_context_field(&terminal.command, MAX_HANDOFF_SIGNAL_CHARS)
                            {
                                text.push_str("Shell: ");
                                text.push_str(&cmd);
                                if let Some(code) = terminal.exit_code {
                                    text.push_str(&format!(" (exit {code})"));
                                }
                                text.push('\n');
                                last_changed_file = None;
                            }
                        }
                        _ => {}
                    }
                }
            }
            AgentEvent::ToolUpdate(update) => {
                if update.status == Some(ToolStatus::Failed)
                    && let Some(title) = update
                        .title
                        .as_deref()
                        .and_then(|t| prepare_context_field(t, MAX_HANDOFF_SIGNAL_CHARS))
                {
                    flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                    text.push_str("Tool (failed): ");
                    text.push_str(&title);
                    text.push('\n');
                    last_changed_file = None;
                }
                if let Some(content) = &update.content {
                    for item in content {
                        if let ToolContent::Diff(diff) = item {
                            flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                            push_changed_file(&mut text, &mut last_changed_file, &diff.path);
                        }
                    }
                }
            }
            AgentEvent::Diff(diff) => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                push_changed_file(&mut text, &mut last_changed_file, &diff.path);
            }
            AgentEvent::ShellOutput {
                command, exit_code, ..
            } => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                if let Some(command) = prepare_context_field(command, MAX_HANDOFF_SIGNAL_CHARS) {
                    text.push_str("Shell: ");
                    text.push_str(&command);
                    if let Some(code) = exit_code.filter(|&code| code != 0) {
                        text.push_str(&format!(" (exit {code})"));
                    }
                    text.push('\n');
                    last_changed_file = None;
                }
            }
            AgentEvent::Compacted { summary, .. } => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                if let Some(summary) = prepare_context_field(summary, MAX_HANDOFF_MESSAGE_CHARS) {
                    text.push_str("Compacted context: ");
                    text.push_str(&summary);
                    text.push('\n');
                    last_changed_file = None;
                }
            }
            AgentEvent::Error(error) => {
                flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
                if let Some(message) =
                    prepare_context_field(&error.message, MAX_HANDOFF_SIGNAL_CHARS)
                {
                    text.push_str("Error: ");
                    text.push_str(&message);
                    text.push('\n');
                    last_changed_file = None;
                }
            }
            _ => {}
        }
    }
    flush_assistant(&mut text, &mut assistant, &mut last_changed_file);
    let text_chars = text.chars().count();
    let compact = if text_chars <= HANDOFF_CONTEXT_CHARS {
        text
    } else {
        let head = truncate_chars(&text, HANDOFF_HEAD_CHARS);
        let tail = tail_chars(&text, HANDOFF_TAIL_CHARS);
        let kept = head.chars().count() + tail.chars().count();
        let omitted = text_chars.saturating_sub(kept);
        format!("{head}\n[...{omitted} characters of earlier transcript omitted...]\n{tail}")
    };
    (!compact.trim().is_empty()).then_some(compact)
}

fn load_switch_account_context(
    handoff_transcript: Option<PathBuf>,
    source: Option<Source>,
    native_id: Option<String>,
    stores: Option<Stores>,
    cutoff: Option<usize>,
    fallback_context: Option<String>,
) -> Option<String> {
    let handoff_events = handoff_transcript
        .and_then(|transcript| crate::handoff::parse_transcript_events(&transcript).ok());
    let resolved_source = source.or_else(|| {
        let native_id = native_id?;
        let stores = stores?;
        history::scan(&stores)
            .into_iter()
            .find(|found| found.native_id == native_id)
            .map(|found| found.source)
    });
    let source_events = resolved_source.and_then(|source| {
        history::load_complete(&source, false)
            .ok()
            .map(|events| match cutoff {
                Some(turn) => history::truncate(&events, turn),
                None => events,
            })
    });
    let events = match (handoff_events, source_events) {
        (Some(mut handoff), Some(local)) => {
            handoff.extend(local.into_iter().map(|event| match event {
                AgentEvent::UserMessage(text) => match unwrap_handoff_prompt(&text) {
                    Some(prompt) => AgentEvent::UserMessage(prompt.to_string()),
                    None => AgentEvent::UserMessage(text),
                },
                other => other,
            }));
            Some(handoff)
        }
        (Some(handoff), None) => Some(match cutoff {
            Some(turn) => history::truncate(&handoff, turn),
            None => handoff,
        }),
        (None, Some(local)) => Some(local),
        (None, None) => None,
    };
    match events {
        Some(events) => compact_handoff_context(&events),
        None if cutoff.is_none() => fallback_context,
        None => None,
    }
}

fn atomic_write_path(path: &Path) -> PathBuf {
    let mut resolved = path.to_path_buf();
    for _ in 0..16 {
        let Ok(metadata) = std::fs::symlink_metadata(&resolved) else {
            break;
        };
        if !metadata.file_type().is_symlink() {
            break;
        }
        let Ok(target) = std::fs::read_link(&resolved) else {
            break;
        };
        resolved = if target.is_absolute() {
            target
        } else {
            resolved
                .parent()
                .map_or_else(|| target.clone(), |parent| parent.join(&target))
        };
    }
    resolved
}

fn cleared_native_path(data: &Path, native: &str) -> PathBuf {
    let digest = Sha256::digest(native.as_bytes());
    let name = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    data.join(CLEARED_DIR).join(name)
}

fn load_cleared_native(data: &Path) -> HashSet<String> {
    std::fs::read_dir(data.join(CLEARED_DIR))
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .collect()
}

fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let path = atomic_write_path(path);
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("state file has no parent directory"))?;
    std::fs::create_dir_all(parent)?;
    let mut file = match tempfile::NamedTempFile::new_in(parent) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return std::fs::write(&path, text);
        }
        Err(error) => return Err(error),
    };
    file.write_all(text.as_bytes())?;
    file.flush()?;
    file.persist(&path)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Ok(())
}

fn capabilities(provider: ProviderId) -> Capabilities {
    let models = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(id, label)| ModelInfo {
                id: (*id).into(),
                label: (*label).into(),
                efforts: Vec::new(),
            })
            .collect()
    };
    let efforts = |names: &[&str]| names.iter().map(|name| (*name).into()).collect();
    let modes = |names: &[&str]| {
        names
            .iter()
            .map(|name| ModeInfo {
                id: (*name).into(),
                label: (*name).into(),
            })
            .collect()
    };
    let slash = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, description)| SlashCommand {
                name: (*name).into(),
                description: (*description).into(),
            })
            .collect()
    };
    match provider {
        ProviderId::Claude => Capabilities {
            fork: true,
            revert: false,
            steer: true,
            compact: true,
            review: true,
            images: true,
            mentions: true,
            subagents: true,
            mcp_status: true,
            session_list: true,
            models: models(&[
                ("claude-opus-4-6", "Claude Opus 4.6"),
                ("claude-sonnet-4-6", "Claude Sonnet 4.6"),
                ("claude-haiku-4-5", "Claude Haiku 4.5"),
            ]),
            efforts: efforts(&["low", "medium", "high", "max"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["ask", "accept-edits", "bypass"]),
            slash_commands: slash(&[
                ("compact", "Summarize conversation to free context"),
                ("review", "Review current code changes"),
                ("context", "Inspect context window usage"),
                ("mcp", "Inspect MCP servers"),
            ]),
            ..Capabilities::default()
        },
        ProviderId::Codex => Capabilities {
            fork: true,
            revert: true,
            steer: true,
            compact: true,
            review: true,
            goals: true,
            images: true,
            mentions: true,
            subagents: true,
            mcp_status: true,
            in_app_login: true,
            session_list: true,
            models: models(&[
                ("gpt-5.4", "GPT-5.4"),
                ("gpt-5.3-codex", "GPT-5.3 Codex"),
                ("gpt-5.3-codex-spark", "GPT-5.3 Codex Spark"),
                ("gpt-5.2-codex", "GPT-5.2 Codex"),
            ]),
            efforts: efforts(&["low", "medium", "high", "xhigh"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["read-only", "auto", "full-access"]),
            slash_commands: slash(&[
                ("compact", "Summarize conversation to free context"),
                ("review", "Review current code changes"),
                ("diff", "Show working tree changes"),
                ("status", "Show session and account status"),
            ]),
            ..Capabilities::default()
        },
        ProviderId::Devin => Capabilities {
            images: true,
            mentions: true,
            session_list: true,
            models: models(&[
                ("devin-adaptive", "Devin Adaptive"),
                ("devin-fast", "Devin Fast"),
            ]),
            efforts: efforts(&["low", "medium", "high"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["ask", "accept-edits"]),
            slash_commands: slash(&[("session-stats", "Show session statistics")]),
            ..Capabilities::default()
        },
        ProviderId::Cursor => Capabilities {
            images: true,
            mentions: true,
            mcp_status: true,
            session_list: true,
            models: models(&[
                ("auto", "Auto"),
                ("claude-4.5-sonnet", "Claude 4.5 Sonnet"),
                ("gpt-5.3-codex", "GPT-5.3 Codex"),
                ("composer-1", "Composer 1"),
            ]),
            efforts: efforts(&["low", "medium", "high"]),
            modes: modes(&["agent", "plan", "ask"]),
            permission_modes: modes(&["ask", "accept-edits", "bypass"]),
            ..Capabilities::default()
        },
    }
}

fn checking() -> UsageState {
    UsageState::Unavailable("Checking usage…".into())
}

fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    history::project_id(a) == history::project_id(b)
}

fn read_project_config(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;

    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_PROJECT_CONFIG_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PROJECT_CONFIG_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "project configuration exceeded the size limit",
        ));
    }
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

fn config_bool(table: &toml::Table, snake: &str, camel: &str) -> Option<bool> {
    table
        .get(snake)
        .and_then(toml::Value::as_bool)
        .or_else(|| table.get(camel).and_then(toml::Value::as_bool))
}

fn enclosing_git_root(cwd: &Path) -> Option<PathBuf> {
    let output = crate::process::git_command()
        .current_dir(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!root.is_empty()).then_some(PathBuf::from(root))
}

enum WorktreeSetupSelection {
    Trusted(WorktreeSetupScript),
    Untrusted { name: String },
}

fn hex_digest(digest: &[u8]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash_trust_part(hash: &mut Sha256, text: &str) {
    hash.update((text.len() as u64).to_le_bytes());
    hash.update(text.as_bytes());
}

fn worktree_setup_trust_key(project_root: &Path, command: &str) -> String {
    let mut hash = Sha256::new();
    hash_trust_part(&mut hash, &project_root.to_string_lossy());
    hash_trust_part(&mut hash, command);
    hex_digest(&hash.finalize())
}

fn git_common_dir(root: &Path) -> Option<PathBuf> {
    let output = crate::process::git_command()
        .current_dir(root)
        .args(["rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    if path.as_os_str().is_empty() {
        return None;
    }
    Some(if path.is_absolute() {
        path
    } else {
        root.join(path)
    })
}

fn worktree_setup_trust_path(project_root: &Path) -> Option<PathBuf> {
    Some(git_common_dir(project_root)?.join("info/hyperlattice-trusted-worktree-setups"))
}

fn worktree_setup_is_trusted(script: &WorktreeSetupScript) -> bool {
    let Some(path) = worktree_setup_trust_path(&script.project_root) else {
        return false;
    };
    let key = worktree_setup_trust_key(&script.project_root, &script.command);
    std::fs::read_to_string(path)
        .ok()
        .is_some_and(|trusted| trusted.lines().any(|line| line.trim() == key))
}

fn find_worktree_setup_script(cwd: &Path) -> Result<Option<WorktreeSetupScript>, String> {
    let direct = cwd.join(".hyperlattice.toml");
    let config_root = if direct.is_file() {
        cwd.to_owned()
    } else {
        let Some(root) =
            enclosing_git_root(cwd).filter(|root| root.join(".hyperlattice.toml").is_file())
        else {
            return Ok(None);
        };
        root
    };
    let config_root = std::fs::canonicalize(&config_root)
        .map_err(|error| format!("could not resolve {}: {error}", config_root.display()))?;
    let config_path = config_root.join(".hyperlattice.toml");
    let text = read_project_config(&config_path).map_err(|error| error.to_string())?;
    let table = text
        .parse::<toml::Table>()
        .map_err(|error| format!("{} is invalid TOML: {error}", config_path.display()))?;
    let Some(scripts) = table.get("scripts").and_then(toml::Value::as_table) else {
        return Ok(None);
    };
    for (name, value) in scripts {
        let Some(script) = value.as_table() else {
            continue;
        };
        if !config_bool(script, "run_on_worktree_create", "runOnWorktreeCreate").unwrap_or(false) {
            continue;
        }
        let Some(command) = script
            .get("command")
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
        else {
            continue;
        };
        let timeout = script
            .get("timeout_secs")
            .and_then(toml::Value::as_integer)
            .and_then(|seconds| u64::try_from(seconds).ok())
            .filter(|seconds| *seconds > 0)
            .map(Duration::from_secs);
        return Ok(Some(WorktreeSetupScript {
            name: name.clone(),
            command: command.to_owned(),
            concurrent: config_bool(script, "async", "async").unwrap_or(true),
            timeout,
            project_root: config_root.clone(),
        }));
    }
    Ok(None)
}

fn worktree_setup_script(cwd: &Path) -> Result<Option<WorktreeSetupSelection>, String> {
    let Some(script) = find_worktree_setup_script(cwd)? else {
        return Ok(None);
    };
    if worktree_setup_is_trusted(&script) {
        Ok(Some(WorktreeSetupSelection::Trusted(script)))
    } else {
        Ok(Some(WorktreeSetupSelection::Untrusted {
            name: script.name.clone(),
        }))
    }
}

/// Trust the exact worktree setup command currently configured for this
/// project on this machine. The trust record lives in Git's local metadata,
/// not in the repository contents.
pub fn trust_worktree_setup(cwd: &Path) -> Result<Option<String>, String> {
    let Some(script) = find_worktree_setup_script(cwd)? else {
        return Ok(None);
    };
    let key = worktree_setup_trust_key(&script.project_root, &script.command);
    let Some(path) = worktree_setup_trust_path(&script.project_root) else {
        return Err("could not locate Git local metadata for this project".into());
    };
    let already = std::fs::read_to_string(&path)
        .ok()
        .is_some_and(|trusted| trusted.lines().any(|line| line.trim() == key));
    if already {
        return Ok(Some(key));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    use std::io::Write as _;
    writeln!(file, "{key}").map_err(|error| error.to_string())?;
    Ok(Some(key))
}

fn create_worktree_setup_log(path: &Path) -> Result<std::fs::File, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    Ok(file)
}

type SetupLog = std::sync::Arc<std::sync::Mutex<(std::fs::File, usize, bool)>>;

async fn copy_setup_output<R>(mut reader: R, log: SetupLog)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = [0; 8192];
    loop {
        let count = match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        let Ok(mut guard) = log.lock() else {
            break;
        };
        let (file, seen, truncated) = &mut *guard;
        use std::io::Write as _;
        if *seen < MAX_WORKTREE_SETUP_LOG_BYTES {
            let allowed = (MAX_WORKTREE_SETUP_LOG_BYTES - *seen).min(count);
            let _ = file.write_all(&buffer[..allowed]);
            if allowed < count && !*truncated {
                let _ = file.write_all(b"\n[setup output truncated]\n");
                *truncated = true;
            }
        } else if !*truncated {
            let _ = file.write_all(b"\n[setup output truncated]\n");
            *truncated = true;
        }
        *seen = seen.saturating_add(count);
    }
}

#[cfg(unix)]
fn signal_setup_process_group(pid: u32, signal: rustix::process::Signal) -> bool {
    let Some(group) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    rustix::process::kill_process_group(group, signal).is_ok()
}

struct SetupChildGuard(Option<u32>);

impl SetupChildGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for SetupChildGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0 {
            let _ = signal_setup_process_group(pid, rustix::process::Signal::TERM);
            let _ = signal_setup_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

async fn terminate_worktree_setup_child(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    let pid = child.id();
    #[cfg(unix)]
    if let Some(pid) = pid {
        let _ = signal_setup_process_group(pid, rustix::process::Signal::TERM);
    }
    #[cfg(unix)]
    tokio::time::sleep(WORKTREE_SETUP_STOP_GRACE).await;
    #[cfg(unix)]
    if let Some(pid) = pid {
        // The shell is still unreaped here, so its process-group number cannot
        // have been recycled while cleanup was waiting.
        let _ = signal_setup_process_group(pid, rustix::process::Signal::KILL);
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

async fn run_worktree_setup_script(
    script: WorktreeSetupScript,
    cwd: PathBuf,
    log_path: PathBuf,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let log = create_worktree_setup_log(&log_path)?;
    let log = std::sync::Arc::new(std::sync::Mutex::new((log, 0usize, false)));
    let shell = if cfg!(windows) { "cmd" } else { "/bin/sh" };
    let shell_args: &[&str] = if cfg!(windows) { &["/C"] } else { &["-c"] };
    let mut process = crate::process::command(shell);
    process
        .args(shell_args)
        .arg(&script.command)
        .current_dir(&cwd)
        .env("HYPERLATTICE_WORKTREE_PATH", &cwd)
        .env("HYPERLATTICE_PROJECT_ROOT", &script.project_root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    process.process_group(0);
    let mut child = process.spawn().map_err(|error| error.to_string())?;
    let mut guard = SetupChildGuard(child.id());
    let mut stdout = child
        .stdout
        .take()
        .map(|stdout| tokio::spawn(copy_setup_output(stdout, log.clone())));
    let mut stderr = child
        .stderr
        .take()
        .map(|stderr| tokio::spawn(copy_setup_output(stderr, log.clone())));

    enum Wait {
        Exited(std::io::Result<std::process::ExitStatus>),
        Cancelled,
    }

    let wait_or_cancel = async {
        loop {
            tokio::select! {
                status = child.wait() => break Wait::Exited(status),
                changed = cancel.changed() => {
                    if changed.is_err() || *cancel.borrow() {
                        break Wait::Cancelled;
                    }
                }
            }
        }
    };
    let outcome = if let Some(limit) = script.timeout {
        match tokio::time::timeout(limit, wait_or_cancel).await {
            Ok(outcome) => outcome,
            Err(_) => {
                terminate_worktree_setup_child(&mut child).await;
                guard.disarm();
                for task in [&mut stdout, &mut stderr].into_iter().flatten() {
                    let _ = tokio::time::timeout(Duration::from_millis(200), task).await;
                }
                return Err(format!("timed out after {} seconds", limit.as_secs()));
            }
        }
    } else {
        wait_or_cancel.await
    };
    if matches!(outcome, Wait::Cancelled) {
        terminate_worktree_setup_child(&mut child).await;
        guard.disarm();
        for task in [&mut stdout, &mut stderr].into_iter().flatten() {
            let _ = tokio::time::timeout(Duration::from_millis(200), task).await;
        }
        return Err("cancelled".into());
    }
    let Wait::Exited(waited) = outcome else {
        unreachable!()
    };
    let status = waited.map_err(|error| error.to_string())?;
    guard.disarm();
    for task in [&mut stdout, &mut stderr].into_iter().flatten() {
        let _ = tokio::time::timeout(Duration::from_millis(200), task).await;
    }
    if status.success() {
        Ok(())
    } else {
        Err(format!("exited with {status}"))
    }
}

fn prompt_commands(cwd: &Path) -> Vec<PromptCommand> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(cwd.join(".hyperlattice/commands"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect()
        })
        .unwrap_or_default();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let name = path.file_stem()?.to_str()?.to_owned();
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return None;
            }
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if !metadata.file_type().is_file() {
                return None;
            }
            let text = read_project_config(&path).ok()?.replace("\r\n", "\n");
            let mut description = "Project prompt".to_owned();
            let mut body = text.as_str();
            if let Some(rest) = text.strip_prefix("---\n") {
                let mut end = None;
                let mut offset = 0;
                for line in rest.lines() {
                    if line == "---" {
                        end = Some(offset);
                        break;
                    }
                    offset += line.len() + 1;
                }
                if let Some(end) = end {
                    for line in rest[..end].lines() {
                        if let Some(value) = line.strip_prefix("description:") {
                            let value = value.trim().trim_matches('"').trim_matches('\'');
                            if !value.is_empty() {
                                description = value.to_owned();
                            }
                        }
                    }
                    body = rest[end + 3..].trim_start();
                }
            }
            let prompt = body.trim().to_owned();
            (!prompt.is_empty()).then_some(PromptCommand {
                name,
                description,
                prompt,
            })
        })
        .collect()
}

fn first_line_title(text: &str) -> Option<String> {
    hl_core::clean_session_title(text)
}

async fn run(
    options: LiveOptions,
    connector: Connector,
    mut commands: mpsc::UnboundedReceiver<EngineCommand>,
    events: mpsc::UnboundedSender<EngineEvent>,
    shutdown_finished: mpsc::UnboundedSender<()>,
    wait_for_worktree_setup: bool,
) {
    let profiles = Profiles::load(options.data.clone(), options.adopt);
    let owners = std::fs::read_to_string(options.data.join(OWNERS_FILE))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default();
    let (agent_notices, mut agent_rx) = mpsc::unbounded_channel();
    let mut initial_capabilities: HashMap<AccountId, Capabilities> = profiles
        .accounts()
        .iter()
        .map(|record| (record.id, capabilities(record.provider)))
        .collect();
    load_options(&options.data, &mut initial_capabilities);
    let mut live = Live {
        data: options.data.clone(),
        profiles,
        usage: HashMap::new(),
        capabilities: initial_capabilities,
        sessions: HashMap::new(),
        handoffs: HashMap::new(),
        stored_configs: load_session_configs(&options.data),
        configs: load_usage_resumes(&options.data)
            .into_iter()
            .map(|(session, reset)| {
                (
                    session,
                    SessionConfig {
                        usage_resume_reset: Some(reset),
                        ..SessionConfig::default()
                    },
                )
            })
            .collect(),
        goals: HashMap::new(),
        projects: HashMap::new(),
        owners,
        archived: load_archived(&options.data),
        archive_order_runtime: Vec::new(),
        launches: HashMap::new(),
        agents: HashMap::new(),
        active_turns: HashSet::new(),
        worktree_setups: HashMap::new(),
        pending_replacements: HashMap::new(),
        turn_queues: HashMap::new(),
        history_generation: HashMap::new(),
        cursor_warm_pending: HashMap::new(),
        cursor_warming: HashSet::new(),
        history_tail_fingerprints: HashMap::new(),
        cleared_native: load_cleared_native(&options.data),
        steered: HashSet::new(),
        reverting: HashMap::new(),
        superseded: HashMap::new(),
        resume_contexts: HashMap::new(),
        pending_switch_contexts: HashMap::new(),
        agent_notices,
        connector,
        ledger: std::sync::Arc::new(std::sync::Mutex::new(spend::Ledger::load(
            &options.data.join("token-spend.json"),
        ))),
        spend: HashMap::new(),
        search_index: history::search::SearchIndex::new(),
        tasks: JoinSet::new(),
        next_ticket: 0,
        signing_in: None,
        events,
    };
    if options.adopt {
        live.recover_devin_swap();
    }
    let found = if options.scan_history {
        let stores = live.stores(None);
        let cache = options.data.join("history-scan");
        let (cache_path, hit) = history::scan_cache_lookup(&stores, &cache);
        match hit {
            Some(found) => found,
            None => tokio::task::spawn_blocking(move || {
                history::scan_cached_with_path(&stores, &cache, cache_path)
            })
            .await
            .unwrap_or_default(),
        }
    } else {
        Vec::new()
    };
    let workspace = options
        .workspace
        .as_deref()
        .map(|dir| live.project_for(dir));
    for item in found {
        if !live.cleared_native.contains(&item.native_id) {
            live.insert(item, true);
        }
    }
    live.import_handoff_inbox();
    live.resolve_usage_resume_configs();
    live.rebuild_archive_order();
    let mut sessions: Vec<SessionMeta> = live
        .sessions
        .values()
        .map(|entry| entry.meta.clone())
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    let account_ids: Vec<AccountId> = live.profiles.accounts().iter().map(|r| r.id).collect();
    live.emit(EngineEvent::Snapshot(Snapshot {
        accounts: account_ids
            .iter()
            .filter_map(|&id| live.profiles.account(id, None))
            .collect(),
        projects: live.projects.values().cloned().collect(),
        sessions,
        usage: account_ids.iter().map(|&id| (id, checking())).collect(),
        capabilities: account_ids
            .iter()
            .filter_map(|&id| live.capabilities.get(&id).map(|c| (id, c.clone())))
            .collect(),
        turn_queues: live
            .turn_queues
            .iter()
            .map(|(session, queue)| (*session, Live::queue_entries_for(queue)))
            .collect(),
        workspace,
        configs: live
            .configs
            .iter()
            .map(|(session, config)| (*session, config.clone()))
            .collect(),
        archive_order: live.archive_order(),
    }));
    let configured: Vec<(SessionId, SessionConfig)> = live
        .configs
        .iter()
        .filter(|(_, config)| *config != &SessionConfig::default())
        .map(|(session, config)| (*session, config.clone()))
        .collect();
    for (session, config) in configured {
        live.emit(EngineEvent::SessionConfig { session, config });
    }
    if options.startup_usage {
        for id in account_ids {
            live.refresh(id);
        }
    }
    if options.startup_spend {
        live.tally(None);
    }
    let mut interval = interval_at(Instant::now() + REFRESH_INTERVAL, REFRESH_INTERVAL);
    let mut handoff_inbox = interval_at(
        Instant::now() + HANDOFF_INBOX_INTERVAL,
        HANDOFF_INBOX_INTERVAL,
    );
    let mut shutting_down = false;
    let mut commands_open = true;
    let mut usage_resume = interval_at(
        Instant::now() + USAGE_RESUME_INTERVAL,
        USAGE_RESUME_INTERVAL,
    );
    loop {
        tokio::select! {
            command = commands.recv(), if commands_open => match command {
                Some(EngineCommand::Shutdown) if !shutting_down => {
                    live.close_all_agents();
                    if live.worktree_setups.is_empty() {
                        break;
                    }
                    if !wait_for_worktree_setup {
                        live.cancel_all_worktree_setups();
                    }
                    shutting_down = true;
                }
                Some(EngineCommand::CancelWorktreeSetup { session }) if shutting_down => {
                    live.cancel_worktree_setup(session);
                }
                Some(command) if !shutting_down => live.handle(command),
                Some(_) => {}
                None => {
                    commands_open = false;
                    if !shutting_down {
                        live.close_all_agents();
                        if live.worktree_setups.is_empty() {
                            break;
                        }
                        if !wait_for_worktree_setup {
                            live.cancel_all_worktree_setups();
                        }
                        shutting_down = true;
                    }
                }
            },
            notice = agent_rx.recv() => {
                if let Some(notice) = notice {
                    live.handle_notice(notice);
                }
            }
            result = live.tasks.join_next(), if !live.tasks.is_empty() => {
                if let Some(Ok(job)) = result {
                    live.complete(job);
                }
                if shutting_down && live.worktree_setups.is_empty() {
                    break;
                }
            }
            _ = handoff_inbox.tick() => {
                live.import_handoff_inbox();
            }
            _ = usage_resume.tick() => {
                live.fire_usage_resumes();
            }
            _ = interval.tick() => {
                let ids: Vec<AccountId> = live.profiles.accounts().iter().map(|r| r.id).collect();
                for id in ids {
                    live.refresh(id);
                }
                live.tally(None);
            }
        }
    }
    let _ = shutdown_finished.send(());
}

impl Live {
    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn rebuild_archive_order(&mut self) {
        let mut ordered = Vec::new();
        let mut seen_native = HashSet::new();
        let mut seen_sessions = HashSet::new();
        for native in &self.archived.order {
            if seen_native.insert(native.as_str()) {
                ordered.push(ArchiveOrderEntry::Native(native.clone()));
            }
        }
        for entry in self.sessions.values() {
            if let Some(native) = entry.native.as_deref()
                && seen_native.contains(native)
            {
                seen_sessions.insert(entry.meta.id);
            }
        }
        let mut missing: Vec<_> = self
            .sessions
            .values()
            .filter(|entry| entry.meta.archived && !seen_sessions.contains(&entry.meta.id))
            .map(|entry| entry.meta.id)
            .collect();
        missing.sort_unstable();
        ordered.extend(missing.into_iter().map(ArchiveOrderEntry::Session));
        self.archive_order_runtime = ordered;
    }

    fn refresh_archived_from_disk(&mut self) -> bool {
        let Ok(_lock) = lock_archived(&self.profiles.data) else {
            return false;
        };
        let Ok(saved) = read_archived(&self.profiles.data) else {
            return false;
        };
        if saved.order != self.archived.order {
            self.archived = saved;
            true
        } else {
            false
        }
    }

    fn sync_native_archived_flags(&mut self, skip: Option<SessionId>) -> bool {
        let mut changed_ids = Vec::new();
        for (&id, entry) in &mut self.sessions {
            if Some(id) == skip || self.handoffs.contains_key(&id) {
                continue;
            }
            let Some(native) = entry.native.as_deref() else {
                continue;
            };
            let should_archive = self.archived.contains(native);
            if entry.meta.archived != should_archive {
                entry.meta.archived = should_archive;
                changed_ids.push(id);
            }
        }
        changed_ids.sort_unstable();
        let any = !changed_ids.is_empty();
        for id in changed_ids {
            if let Some(entry) = self.sessions.get(&id) {
                self.emit(EngineEvent::SessionUpserted(entry.meta.clone()));
            }
        }
        any
    }

    fn prune_archive_order_session(&mut self, session: SessionId) {
        self.archive_order_runtime
            .retain(|entry| *entry != ArchiveOrderEntry::Session(session));
    }

    fn reconcile_archive_order(&mut self) {
        let persisted: Vec<String> = {
            let mut seen = HashSet::new();
            self.archived
                .order
                .iter()
                .filter(|native| seen.insert(native.as_str()))
                .cloned()
                .collect()
        };
        let persisted_set: HashSet<&str> = persisted.iter().map(String::as_str).collect();
        let native_backed: HashSet<SessionId> = self
            .sessions
            .iter()
            .filter_map(|(session, entry)| {
                (entry.native.is_some() && !self.handoffs.contains_key(session)).then_some(*session)
            })
            .collect();
        // The shared file is authoritative for native chats, including native IDs
        // not yet loaded into `self.sessions` before a post-startup rescan.
        // Unbound chats have no persistent native key, so keep their runtime
        // positions while replacing existing native slots in the persisted order.
        // Persisted entries newly learned from another process are inserted
        // relative to their nearest persisted neighbor rather than taking an
        // older entry's slot.
        let runtime_native: HashSet<String> = self
            .archive_order_runtime
            .iter()
            .filter_map(|entry| match entry {
                ArchiveOrderEntry::Native(native) if persisted_set.contains(native.as_str()) => {
                    Some(native.clone())
                }
                _ => None,
            })
            .collect();
        let replacements: Vec<String> = persisted
            .iter()
            .filter(|native| runtime_native.contains(native.as_str()))
            .cloned()
            .collect();
        let mut merged = Vec::new();
        let mut next_replacement = 0;
        for entry in self.archive_order_runtime.drain(..) {
            match entry {
                ArchiveOrderEntry::Native(native) => {
                    if persisted_set.contains(native.as_str())
                        && let Some(ordered) = replacements.get(next_replacement)
                    {
                        merged.push(ArchiveOrderEntry::Native(ordered.clone()));
                        next_replacement += 1;
                    }
                }
                ArchiveOrderEntry::Session(session) => {
                    if self.sessions.contains_key(&session) && !native_backed.contains(&session) {
                        merged.push(ArchiveOrderEntry::Session(session));
                    }
                }
            }
        }

        let mut insertions = Vec::new();
        let mut pending = Vec::new();
        for native in &persisted {
            if runtime_native.contains(native.as_str()) {
                if !pending.is_empty() {
                    insertions.push((
                        Some(ArchiveOrderEntry::Native(native.clone())),
                        std::mem::take(&mut pending),
                    ));
                }
            } else {
                pending.push(ArchiveOrderEntry::Native(native.clone()));
            }
        }
        if !pending.is_empty() {
            insertions.push((None, pending));
        }
        for (anchor, entries) in insertions {
            if let Some(anchor) = anchor
                && let Some(position) = merged.iter().position(|entry| entry == &anchor)
            {
                merged.splice(position..position, entries);
            } else {
                merged.extend(entries);
            }
        }

        let mut seen = HashSet::new();
        merged.retain(|entry| seen.insert(entry.clone()));
        self.archive_order_runtime = merged;
    }

    fn archive_order(&self) -> Vec<SessionId> {
        let native_sessions: HashMap<&str, SessionId> = self
            .sessions
            .iter()
            .filter_map(|(session, entry)| {
                entry
                    .meta
                    .archived
                    .then(|| entry.native.as_deref().map(|native| (native, *session)))
                    .flatten()
            })
            .collect();
        let mut ordered = Vec::new();
        let mut seen = HashSet::new();
        for entry in &self.archive_order_runtime {
            let session = match entry {
                ArchiveOrderEntry::Native(native) => native_sessions.get(native.as_str()).copied(),
                ArchiveOrderEntry::Session(session) => self
                    .sessions
                    .get(session)
                    .filter(|entry| entry.meta.archived)
                    .map(|_| *session),
            };
            if let Some(session) = session
                && seen.insert(session)
            {
                ordered.push(session);
            }
        }
        let mut missing: Vec<_> = self
            .sessions
            .values()
            .filter(|entry| entry.meta.archived && !seen.contains(&entry.meta.id))
            .map(|entry| entry.meta.id)
            .collect();
        missing.sort_unstable();
        ordered.extend(missing);
        ordered
    }

    fn emit_archive_order(&self) {
        self.emit(EngineEvent::ArchiveOrder {
            sessions: self.archive_order(),
        });
    }

    fn queue_entry(work: &QueuedWork) -> TurnQueueEntry {
        let (kind, text, attachment_count) = match &work.control {
            SessionControl::Prompt { text, attachments } => {
                (TurnQueueKind::Prompt, text.clone(), attachments.len())
            }
            SessionControl::Compact { instructions } => (
                TurnQueueKind::Compact,
                instructions
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Compact the conversation".into()),
                0,
            ),
            SessionControl::Review(target) => {
                let text = match target {
                    ReviewTarget::Uncommitted => "Review uncommitted changes".into(),
                    ReviewTarget::BaseBranch(branch) => format!("Review changes against {branch}"),
                    ReviewTarget::Commit(commit) => format!("Review commit {commit}"),
                    ReviewTarget::Custom(instructions) => instructions.clone(),
                };
                (TurnQueueKind::Review, text, 0)
            }
            _ => (TurnQueueKind::Prompt, String::new(), 0),
        };
        TurnQueueEntry {
            id: work.id,
            kind,
            text: text.into(),
            attachment_count,
            attachment_revision: work.attachment_revision,
        }
    }

    fn queue_entries_for(queue: &VecDeque<QueuedWork>) -> Vec<TurnQueueEntry> {
        queue.iter().map(Self::queue_entry).collect()
    }

    fn emit_turn_queue(&self, session: SessionId) {
        let entries = self
            .turn_queues
            .get(&session)
            .map(Self::queue_entries_for)
            .unwrap_or_default();
        self.emit(EngineEvent::TurnQueue { session, entries });
    }

    fn emit_turn_queue_change(&self, session: SessionId, change: TurnQueueChange) {
        self.emit(EngineEvent::TurnQueueChanges {
            session,
            changes: vec![change],
        });
    }

    fn enqueue_work(&mut self, session: SessionId, id: TurnQueueId, control: SessionControl) {
        let entry = {
            let queue = self.turn_queues.entry(session).or_default();
            if let Some(work) = queue.iter().find(|work| work.id == id) {
                Self::queue_entry(work)
            } else {
                queue.push_back(QueuedWork {
                    id,
                    control,
                    attachment_revision: 0,
                });
                Self::queue_entry(queue.back().expect("a queued work item was just pushed"))
            }
        };
        self.emit_turn_queue_change(session, TurnQueueChange::Enqueued { entry });
    }

    fn clear_turn_queue(&mut self, session: SessionId) {
        if self.turn_queues.remove(&session).is_some() {
            self.emit_turn_queue(session);
        }
    }

    fn cancel_turn_queue(&mut self, session: SessionId) {
        if let Some(queue) = self.turn_queues.remove(&session) {
            let entries = Self::queue_entries_for(&queue);
            if entries.is_empty() {
                self.emit_turn_queue(session);
            } else {
                self.emit(EngineEvent::TurnQueueCancelled { session, entries });
            }
        }
    }

    fn remove_queued_work(&mut self, session: SessionId, id: TurnQueueId) {
        let removed = if let Some(queue) = self.turn_queues.get_mut(&session)
            && let Some(index) = queue.iter().position(|work| work.id == id)
        {
            queue.remove(index);
            if queue.is_empty() {
                self.turn_queues.remove(&session);
            }
            true
        } else {
            false
        };
        let change = if removed {
            TurnQueueChange::Removed { id }
        } else {
            TurnQueueChange::Settled { id }
        };
        self.emit_turn_queue_change(session, change);
    }

    fn move_queued_work(&mut self, session: SessionId, id: TurnQueueId, position: usize) {
        let change = {
            let Some(queue) = self.turn_queues.get_mut(&session) else {
                self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                return;
            };
            let Some(index) = queue.iter().position(|work| work.id == id) else {
                self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                return;
            };
            let Some(work) = queue.remove(index) else {
                return;
            };
            let position = position.min(queue.len());
            queue.insert(position, work);
            TurnQueueChange::Moved { id, position }
        };
        self.emit_turn_queue_change(session, change);
    }

    fn edit_queued_work(
        &mut self,
        session: SessionId,
        id: TurnQueueId,
        text: String,
        attachments: Option<Vec<hl_core::Attachment>>,
    ) {
        if text.trim().is_empty() {
            self.emit_turn_queue(session);
            self.notice(
                NoticeLevel::Warning,
                "Queued prompts cannot be edited to an empty message.",
            );
            return;
        }
        let entry = {
            let Some(queue) = self.turn_queues.get_mut(&session) else {
                self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                self.notice(
                    NoticeLevel::Warning,
                    "That queued prompt already left the queue; the edit was not applied.",
                );
                return;
            };
            let Some(work) = queue.iter_mut().find(|work| work.id == id) else {
                self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                self.notice(
                    NoticeLevel::Warning,
                    "That queued prompt already left the queue; the edit was not applied.",
                );
                return;
            };
            let SessionControl::Prompt {
                text: control_text,
                attachments: control_attachments,
            } = &mut work.control
            else {
                self.emit_turn_queue(session);
                self.notice(
                    NoticeLevel::Warning,
                    "Only queued prompts can be edited in place.",
                );
                return;
            };
            let attachments_unchanged = attachments
                .as_ref()
                .is_none_or(|attachments| attachments == control_attachments);
            if *control_text == text && attachments_unchanged {
                return;
            }
            *control_text = text;
            if let Some(attachments) = attachments {
                *control_attachments = attachments;
                if !attachments_unchanged {
                    work.attachment_revision = work.attachment_revision.wrapping_add(1);
                }
            }
            Self::queue_entry(work)
        };
        self.emit_turn_queue_change(session, TurnQueueChange::Enqueued { entry });
    }

    fn splice_queued_work_attachments(
        &mut self,
        session: SessionId,
        id: TurnQueueId,
        text: Option<String>,
        start: usize,
        remove: usize,
        insert: Vec<hl_core::Attachment>,
    ) {
        if text.as_ref().is_some_and(|text| text.trim().is_empty()) {
            self.emit_turn_queue(session);
            self.notice(
                NoticeLevel::Warning,
                "Queued prompts cannot be edited to an empty message.",
            );
            return;
        }
        if remove == 0 && insert.is_empty() && text.is_none() {
            return;
        }
        let entry = {
            let Some(queue) = self.turn_queues.get_mut(&session) else {
                self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                self.notice(
                    NoticeLevel::Warning,
                    "That queued prompt already left the queue; the attachments were not changed.",
                );
                return;
            };
            let Some(work) = queue.iter_mut().find(|work| work.id == id) else {
                self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                self.notice(
                    NoticeLevel::Warning,
                    "That queued prompt already left the queue; the attachments were not changed.",
                );
                return;
            };
            let SessionControl::Prompt {
                text: control_text,
                attachments: control_attachments,
            } = &mut work.control
            else {
                self.emit_turn_queue(session);
                self.notice(
                    NoticeLevel::Warning,
                    "Only queued prompts can receive attachment edits in place.",
                );
                return;
            };
            let len = control_attachments.len();
            if start > len || remove > len - start {
                self.emit_turn_queue(session);
                self.notice(
                    NoticeLevel::Warning,
                    "That attachment edit no longer applies to the queued prompt.",
                );
                return;
            }
            let end = start + remove;
            let text_unchanged = text.as_ref().is_none_or(|text| *control_text == *text);
            let splice_unchanged =
                insert.len() == remove && &control_attachments[start..end] == insert.as_slice();
            if text_unchanged && splice_unchanged {
                return;
            }
            if let Some(text) = text {
                *control_text = text;
            }
            drop(control_attachments.splice(start..end, insert));
            if !splice_unchanged {
                work.attachment_revision = work.attachment_revision.wrapping_add(1);
            }
            Self::queue_entry(work)
        };
        self.emit_turn_queue_change(session, TurnQueueChange::Enqueued { entry });
    }

    fn steer_queued_work(&mut self, session: SessionId, id: TurnQueueId) {
        let work = {
            let Some(queue) = self.turn_queues.get_mut(&session) else {
                self.emit_turn_queue(session);
                return;
            };
            if queue.front().is_none_or(|work| {
                work.id != id || !matches!(work.control, SessionControl::Prompt { .. })
            }) {
                self.emit_turn_queue(session);
                return;
            }
            let Some(work) = queue.pop_front() else {
                self.emit_turn_queue(session);
                return;
            };
            if queue.is_empty() {
                self.turn_queues.remove(&session);
            }
            work
        };
        let id = work.id;
        let attachment_revision = work.attachment_revision;
        let SessionControl::Prompt { text, attachments } = work.control else {
            return;
        };
        self.emit_turn_queue_change(session, TurnQueueChange::Removed { id });
        if let Err(control) =
            self.try_dispatch(session, SessionControl::Steer { text, attachments })
        {
            let control = match control {
                SessionControl::Steer { text, attachments } => {
                    SessionControl::Prompt { text, attachments }
                }
                control => control,
            };
            {
                let queue = self.turn_queues.entry(session).or_default();
                queue.push_front(QueuedWork {
                    id,
                    control,
                    attachment_revision,
                });
            }
            self.emit_turn_queue(session);
        }
    }

    fn start_next_queued(&mut self, session: SessionId) {
        let Some(work) = self
            .turn_queues
            .get_mut(&session)
            .and_then(VecDeque::pop_front)
        else {
            return;
        };
        if self
            .turn_queues
            .get(&session)
            .is_some_and(VecDeque::is_empty)
        {
            self.turn_queues.remove(&session);
        }
        self.emit_turn_queue_change(session, TurnQueueChange::Removed { id: work.id });
        if let Err(control) = self.try_dispatch(session, work.control) {
            {
                let queue = self.turn_queues.entry(session).or_default();
                queue.push_front(QueuedWork {
                    id: work.id,
                    control,
                    attachment_revision: work.attachment_revision,
                });
            }
            self.emit_turn_queue(session);
        }
    }

    fn notice(&self, level: NoticeLevel, text: impl Into<String>) {
        self.emit(EngineEvent::Notice(Notice {
            level,
            text: text.into(),
        }));
    }

    fn label(&self, account: AccountId) -> String {
        self.profiles
            .account(account, None)
            .map_or_else(|| "Account".into(), |a| a.display_name())
    }

    fn provider_of(&self, account: AccountId) -> Option<ProviderId> {
        self.profiles.get(account).map(|record| record.provider)
    }

    fn account_ref(&self, account: AccountId) -> Option<AccountRef> {
        let record = self.profiles.get(account)?;
        Some(AccountRef {
            id: record.id,
            provider: record.provider,
            slug: record.slug.clone(),
        })
    }

    fn stores(&self, account: Option<AccountId>) -> Stores {
        let wanted = |candidate: AccountId| account.is_none_or(|id| id == candidate);
        let mut codex: Vec<(AccountRef, PathBuf)> = Vec::new();
        let mut claude: Vec<(AccountRef, PathBuf)> = Vec::new();
        for record in self.profiles.accounts() {
            match record.provider {
                ProviderId::Codex => {
                    if let Some(home) = self.profiles.codex_store(record.id)
                        && !codex.iter().any(|(_, known)| same_dir(known, &home))
                    {
                        codex.push((
                            AccountRef {
                                id: record.id,
                                provider: record.provider,
                                slug: record.slug.clone(),
                            },
                            home,
                        ));
                    }
                }
                ProviderId::Claude => {
                    if let Some(home) = self.profiles.claude_store(record.id)
                        && home.join("projects").is_dir()
                        && !claude.iter().any(|(_, known)| same_dir(known, &home))
                    {
                        claude.push((
                            AccountRef {
                                id: record.id,
                                provider: record.provider,
                                slug: record.slug.clone(),
                            },
                            home,
                        ));
                    }
                }
                ProviderId::Devin | ProviderId::Cursor => {}
            }
        }
        codex.retain(|(account_ref, _)| wanted(account_ref.id));
        claude.retain(|(account_ref, _)| wanted(account_ref.id));
        let devin_wanted = account
            .and_then(|id| self.provider_of(id))
            .is_none_or(|provider| provider == ProviderId::Devin);
        let devin = if self.profiles.adopt && devin_wanted {
            Stores::default_devin_db().and_then(|db| {
                self.account_ref(AccountSlot::DevinMain.id())
                    .map(|account_ref| (account_ref, db))
            })
        } else {
            None
        };
        let cursor_wanted = account
            .and_then(|id| self.provider_of(id))
            .is_none_or(|provider| provider == ProviderId::Cursor);
        let cursor = if self.profiles.adopt && cursor_wanted {
            Stores::default_cursor_acp_dir().and_then(|dir| {
                self.account_ref(AccountSlot::CursorMain.id())
                    .map(|account_ref| (account_ref, dir))
            })
        } else {
            None
        };
        Stores {
            codex,
            claude,
            devin,
            cursor,
        }
    }

    fn project_for(&mut self, dir: &Path) -> ProjectId {
        let scratch = self.profiles.data.join("scratch");
        let root = if dir.starts_with(&scratch) {
            scratch.as_path()
        } else {
            dir
        };
        let id = history::project_id(root);
        self.projects.entry(id).or_insert_with(|| Project {
            id,
            root: root.to_owned(),
            name: project_name(root),
        });
        id
    }

    fn create_session(&mut self, account: AccountId, project: ProjectId, cwd: Option<PathBuf>) {
        let (Some(_), Some(root)) = (
            self.profiles.get(account),
            self.projects
                .get(&project)
                .map(|project| project.root.clone()),
        ) else {
            return self.notice(NoticeLevel::Warning, "That project or account is gone");
        };
        let cwd = cwd.filter(|path| path.is_dir()).unwrap_or(root);
        let meta = SessionMeta {
            id: SessionId::random(),
            account,
            project,
            title: DRAFT_TITLE.into(),
            cwd,
            branch: None,
            updated_at: Utc::now(),
            archived: false,
            worktree: false,
            parent: None,
        };
        self.sessions.insert(
            meta.id,
            Entry {
                meta: meta.clone(),
                account,
                native: None,
                source: None,
                fork: None,
                history_cutoff: None,
            },
        );
        let id = meta.id;
        self.emit(EngineEvent::SessionUpserted(meta));
        self.emit_prompt_commands(id);
        self.start_agent(id, true);
    }

    fn import_handoff_inbox(&mut self) {
        let inbox = self.data.join("handoffs/inbox");
        for record in crate::handoff::read_inbox_records(&inbox) {
            if record.deleted {
                continue;
            }
            let session = crate::handoff::session_id_for_handoff(&record.id);
            if self.sessions.contains_key(&session) {
                continue;
            }
            let provider = record.provider.as_deref().and_then(ProviderId::parse);
            let Some(account_record) = self
                .profiles
                .accounts()
                .iter()
                .find(|candidate| Some(candidate.provider) == provider)
                .or_else(|| self.profiles.accounts().first())
            else {
                continue;
            };
            let account = account_record.id;
            let account_slug = account_record.slug.clone();
            let new_project = !self
                .projects
                .contains_key(&history::project_id(&record.worktree));
            let project = self.project_for(&record.worktree);
            if new_project && let Some(project) = self.projects.get(&project) {
                self.emit(EngineEvent::ProjectUpserted(project.clone()));
            }
            let branch = crate::process::git_command()
                .arg("-C")
                .arg(&record.worktree)
                .args(["branch", "--show-current"])
                .output()
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| {
                    let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                    (!branch.is_empty()).then_some(branch)
                });
            let meta = SessionMeta {
                id: session,
                account,
                project,
                title: record.title.clone(),
                cwd: record.worktree.clone(),
                branch,
                updated_at: record.received_at,
                archived: record.archived,
                worktree: true,
                parent: None,
            };
            self.sessions.insert(
                session,
                Entry {
                    meta: meta.clone(),
                    account,
                    native: record.native_id.clone(),
                    source: None,
                    fork: None,
                    history_cutoff: None,
                },
            );
            self.restore_session_config(session);
            self.handoffs.insert(
                session,
                HandoffState {
                    id: record.id.clone(),
                    transcript: record.transcript.clone(),
                    context: crate::handoff::transcript_context(&record.transcript, 24_000)
                        .ok()
                        .flatten(),
                },
            );
            self.emit(EngineEvent::SessionUpserted(meta));
            if let Some(native_id) = record.native_id.clone() {
                self.emit(EngineEvent::SessionBound {
                    session,
                    resume_session: history::session_id(&account_slug, &native_id),
                    native_id,
                });
            }
            self.notice(
                NoticeLevel::Success,
                format!("Received handoff \"{}\" in a fresh worktree", record.title),
            );
        }
    }

    fn insert(&mut self, mut found: Found, honor_superseded: bool) -> (SessionMeta, bool, bool) {
        if let Some(owner) = self
            .owners
            .get(&found.native_id)
            .and_then(|slug| self.profiles.by_slug(slug))
            .filter(|record| record.provider == found.account.provider)
        {
            found.account = AccountRef {
                id: owner.id,
                provider: owner.provider,
                slug: owner.slug.clone(),
            };
        }
        if honor_superseded
            && let Some(replacement) = self
                .superseded
                .get(&(found.account.id, found.native_id.clone()))
            && let Some(entry) = self.sessions.get(replacement)
        {
            return (entry.meta.clone(), false, false);
        }
        let id = self
            .sessions
            .iter()
            .find_map(|(&existing_id, entry)| {
                (entry.account == found.account.id
                    && entry.native.as_deref() == Some(found.native_id.as_str()))
                .then_some(existing_id)
            })
            .unwrap_or_else(|| found.session_id());
        let new_project = !self.projects.contains_key(&history::project_id(&found.cwd));
        let project = self.project_for(&found.cwd);
        let previous = self.sessions.get(&id).map(|entry| &entry.meta);
        let changed = previous
            .is_none_or(|meta| meta.updated_at != found.updated_at || meta.title != found.title);
        let meta = SessionMeta {
            id,
            account: found.account.id,
            project,
            title: previous
                .filter(|meta| meta.title != found.title && !changed)
                .map_or(found.title, |meta| meta.title.clone()),
            cwd: found.cwd,
            branch: None,
            updated_at: found.updated_at,
            archived: previous.map_or_else(
                || self.archived.contains(&found.native_id),
                |meta| meta.archived,
            ),
            worktree: previous.is_some_and(|meta| meta.worktree),
            parent: previous.and_then(|meta| meta.parent),
        };
        self.sessions.insert(
            id,
            Entry {
                meta: meta.clone(),
                account: found.account.id,
                native: Some(found.native_id),
                source: Some(found.source),
                fork: None,
                history_cutoff: None,
            },
        );
        self.restore_session_config(id);
        (meta, new_project, changed)
    }

    fn upsert(&mut self, found: Found) -> bool {
        if self.cleared_native.contains(&found.native_id) {
            return false;
        }
        let native_id = found.native_id.clone();
        let account_slug = found.account.slug.clone();
        let (meta, new_project, changed) = self.insert(found, true);
        if new_project && let Some(project) = self.projects.get(&meta.project) {
            self.emit(EngineEvent::ProjectUpserted(project.clone()));
        }
        if changed {
            let session = meta.id;
            self.emit(EngineEvent::SessionUpserted(meta.clone()));
            self.emit(EngineEvent::SessionBound {
                session,
                native_id: native_id.clone(),
                resume_session: history::session_id(&account_slug, &native_id),
            });
            if let Some(config) = self
                .configs
                .get(&session)
                .filter(|config| **config != SessionConfig::default())
            {
                self.emit(EngineEvent::SessionConfig {
                    session,
                    config: config.clone(),
                });
            }
        }
        self.warm_history_cursor(meta.id);
        changed && meta.archived
    }

    fn update(&mut self, session: SessionId, change: impl FnOnce(&mut SessionMeta)) {
        if let Some(entry) = self.sessions.get_mut(&session) {
            change(&mut entry.meta);
            let meta = entry.meta.clone();
            self.emit(EngineEvent::SessionUpserted(meta));
        }
    }

    fn set_archived(&mut self, session: SessionId, archived: bool) {
        if let Some(handoff) = self.handoffs.get(&session) {
            let _ = crate::handoff::update_inbox_record(
                &self.data.join("handoffs/inbox"),
                &handoff.id,
                Some(archived),
                None,
            );
        }
        let native = self
            .sessions
            .get(&session)
            .and_then(|entry| entry.native.clone());
        if let Some(native) = native.clone() {
            self.remember_archived(native, archived);
            self.sync_native_archived_flags(Some(session));
            self.reconcile_archive_order();
        }
        if archived {
            let target = native
                .map(ArchiveOrderEntry::Native)
                .unwrap_or(ArchiveOrderEntry::Session(session));
            if !self.archive_order_runtime.contains(&target) {
                self.archive_order_runtime.push(target);
            }
        } else {
            self.archive_order_runtime.retain(|known| match known {
                ArchiveOrderEntry::Session(id) => *id != session,
                ArchiveOrderEntry::Native(id) => native.as_deref() != Some(id.as_str()),
            });
        }
        self.update(session, |meta| meta.archived = archived);
        self.emit_archive_order();
    }

    fn remember_archived(&mut self, native: String, archived: bool) {
        // Coordinate every process before reading and replacing the shared
        // archive file. The lock is advisory, but all Hyperlattice writers use it.
        let _lock = lock_archived(&self.profiles.data);
        let saved = if _lock.is_ok() {
            read_archived(&self.profiles.data)
        } else {
            Err(std::io::Error::other("couldn't lock archived chats"))
        };
        let (mut set, readable) = match saved {
            Ok(saved) => (saved, true),
            Err(_) => (std::mem::take(&mut self.archived), false),
        };
        let changed = if archived {
            set.insert(native)
        } else {
            set.remove(&native)
        };
        self.archived = set;
        if !readable
            || changed
                && serde_json::to_string_pretty(&self.archived.order).is_ok_and(|text| {
                    write_atomic(&self.profiles.data.join(ARCHIVED_FILE), &text).is_err()
                })
        {
            self.notice(
                NoticeLevel::Warning,
                "Couldn't save archived chats; they will come back after a restart",
            );
        }
    }

    fn handle(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::AddProject { root } => {
                if root.is_dir() {
                    let id = self.project_for(&root);
                    if let Some(project) = self.projects.get(&id) {
                        self.emit(EngineEvent::ProjectUpserted(project.clone()));
                    }
                } else {
                    self.notice(
                        NoticeLevel::Warning,
                        format!("{} is not a folder", root.display()),
                    );
                }
            }
            EngineCommand::RemoveProject { project } => {
                let removed: Vec<SessionId> = self
                    .sessions
                    .values()
                    .filter(|entry| entry.meta.project == project)
                    .map(|entry| entry.meta.id)
                    .collect();
                for session in removed {
                    self.remove_persisted_usage_resume(session);
                    self.close_agent(session);
                    self.sessions.remove(&session);
                    self.configs.remove(&session);
                    self.prune_archive_order_session(session);
                    self.cursor_warm_pending.remove(&session);
                    self.cursor_warming.remove(&session);
                    self.emit(EngineEvent::SessionRemoved(session));
                }
                self.projects.remove(&project);
                self.emit(EngineEvent::ProjectRemoved(project));
            }
            EngineCommand::CreateSession { account, project } => {
                self.create_session(account, project, None)
            }
            EngineCommand::CreateSessionIn {
                account,
                project,
                cwd,
            } => self.create_session(account, project, Some(cwd)),
            EngineCommand::CreateWorktreeSession {
                account,
                project,
                branch,
            } => {
                let (Some(_), Some(root)) = (
                    self.profiles.get(account),
                    self.projects
                        .get(&project)
                        .map(|project| project.root.clone()),
                ) else {
                    return self.notice(NoticeLevel::Warning, "That project or account is gone");
                };
                let (setup, setup_warning) = match worktree_setup_script(&root) {
                    Ok(Some(WorktreeSetupSelection::Trusted(script))) => (Some(script), None),
                    Ok(Some(WorktreeSetupSelection::Untrusted { name })) => {
                        self.notice(
                            NoticeLevel::Error,
                            format!(
                                "Worktree setup script \"{name}\" is not trusted on this machine. Run `hyperlattice trust-worktree-setup` from the project root to trust this exact script, then create the worktree again."
                            ),
                        );
                        return;
                    }
                    Ok(None) => (None, None),
                    Err(error) => (
                        None,
                        Some(format!(
                            "Could not read worktree setup configuration: {error}"
                        )),
                    ),
                };
                let branch = branch
                    .filter(|b| !b.trim().is_empty())
                    .unwrap_or_else(|| format!("hl-{}", Utc::now().format("%m%d-%H%M%S")));
                let wt_dir = root.join(".worktrees").join(branch.replace('/', "-"));
                let created = crate::worktree::create(&root, &branch, &wt_dir);
                match created {
                    Ok(created) => {
                        for warning in created.warnings {
                            self.notice(NoticeLevel::Warning, warning);
                        }
                        let meta = SessionMeta {
                            id: SessionId::random(),
                            account,
                            project,
                            title: format!("worktree:{branch}"),
                            cwd: wt_dir,
                            branch: Some(branch),
                            updated_at: Utc::now(),
                            archived: false,
                            worktree: true,
                            parent: None,
                        };
                        self.sessions.insert(
                            meta.id,
                            Entry {
                                meta: meta.clone(),
                                account,
                                native: None,
                                source: None,
                                fork: None,
                                history_cutoff: None,
                            },
                        );
                        let id = meta.id;
                        self.emit(EngineEvent::SessionUpserted(meta));
                        self.emit_prompt_commands(id);
                        if let Some(warning) = setup_warning {
                            self.notice(NoticeLevel::Warning, warning);
                        }
                        match setup {
                            Some(script) => {
                                if script.concurrent {
                                    self.start_agent(id, true);
                                }
                                self.start_worktree_setup(id, script);
                            }
                            None => self.start_agent(id, true),
                        }
                    }
                    Err(err) => {
                        self.notice(
                            NoticeLevel::Warning,
                            format!("Could not create worktree: {err}"),
                        );
                    }
                }
            }
            EngineCommand::ForkSession { session, at_turn } => {
                self.fork_session(session, at_turn, "fork");
            }
            EngineCommand::CloneSession { session } => {
                self.fork_session(session, None, "clone");
            }
            EngineCommand::CreateSideSession { parent } => {
                let Some(entry) = self.sessions.get(&parent) else {
                    return;
                };
                let side = SessionMeta {
                    id: SessionId::random(),
                    title: format!("Side: {}", entry.meta.title),
                    updated_at: Utc::now(),
                    parent: Some(parent),
                    ..entry.meta.clone()
                };
                let account = entry.account;
                self.sessions.insert(
                    side.id,
                    Entry {
                        meta: side.clone(),
                        account,
                        native: None,
                        source: None,
                        fork: None,
                        history_cutoff: None,
                    },
                );
                let id = side.id;
                self.emit(EngineEvent::SessionUpserted(side));
                self.emit_prompt_commands(id);
            }
            EngineCommand::ChangeDirectory { session, cwd } => {
                if !cwd.is_dir() {
                    return self.notice(
                        NoticeLevel::Warning,
                        format!("{} is not a directory.", cwd.display()),
                    );
                }
                self.close_agent(session);
                self.update(session, |meta| meta.cwd = cwd.clone());
                self.emit_prompt_commands(session);
                self.notice(
                    NoticeLevel::Info,
                    format!("Working directory changed to {}.", cwd.display()),
                );
            }
            EngineCommand::MoveSession { session, project } => {
                let Some(root) = self
                    .projects
                    .get(&project)
                    .map(|project| project.root.clone())
                else {
                    return self.notice(NoticeLevel::Warning, "The project no longer exists.");
                };
                self.close_agent(session);
                self.update(session, |meta| {
                    meta.project = project;
                    meta.cwd = root.clone();
                    meta.branch = None;
                    meta.worktree = false;
                });
                self.emit_prompt_commands(session);
                self.notice(
                    NoticeLevel::Info,
                    format!("Chat moved to {}.", root.display()),
                );
            }
            EngineCommand::SwitchAccount { session, account } => {
                if self.provider_of(account).is_none() {
                    return self.notice(NoticeLevel::Warning, "That account is unavailable.");
                }
                let Some(existing) = self.sessions.get(&session).map(|entry| {
                    (
                        entry.meta.clone(),
                        entry.account,
                        entry.source.clone(),
                        entry.native.clone(),
                        entry.history_cutoff,
                        entry.native.is_none()
                            && entry.source.is_none()
                            && !self.handoffs.contains_key(&session)
                            && !self.active_turns.contains(&session),
                    )
                }) else {
                    return self.notice(NoticeLevel::Warning, "That session no longer exists.");
                };
                let name = self.label(account);
                let (
                    original,
                    parent_account,
                    parent_source,
                    parent_native,
                    parent_cutoff,
                    is_draft,
                ) = existing;
                if original.account == account {
                    return self.notice(NoticeLevel::Info, format!("Already using {name}."));
                }
                let default_cfg = SessionConfig::default();
                if is_draft {
                    self.close_agent(session);
                    if let Some(entry) = self.sessions.get_mut(&session) {
                        entry.meta.account = account;
                        entry.meta.updated_at = Utc::now();
                        entry.account = account;
                        let meta = entry.meta.clone();
                        self.emit(EngineEvent::SessionUpserted(meta));
                    }
                    self.configs.insert(session, default_cfg.clone());
                    self.emit(EngineEvent::SessionConfig {
                        session,
                        config: default_cfg,
                    });
                    if !self.worktree_setup_blocks_turns(session) {
                        self.start_agent(session, true);
                    }
                    self.notice(NoticeLevel::Success, format!("Switched account to {name}."));
                } else {
                    let parent_handoff_transcript = self
                        .handoffs
                        .get(&session)
                        .map(|handoff| handoff.transcript.clone());
                    let fallback_context = self
                        .resume_contexts
                        .get(&session)
                        .map(|context| context.transcript.clone())
                        .or_else(|| {
                            self.handoffs
                                .get(&session)
                                .and_then(|handoff| handoff.context.clone())
                        });
                    let meta = SessionMeta {
                        id: SessionId::random(),
                        account,
                        title: DRAFT_TITLE.into(),
                        updated_at: Utc::now(),
                        parent: Some(session),
                        ..original
                    };
                    let id = meta.id;
                    self.sessions.insert(
                        id,
                        Entry {
                            meta: meta.clone(),
                            account,
                            native: None,
                            source: None,
                            fork: None,
                            history_cutoff: None,
                        },
                    );
                    self.configs.insert(id, default_cfg.clone());
                    self.emit(EngineEvent::SessionUpserted(meta));
                    self.emit_prompt_commands(id);
                    self.emit(EngineEvent::SessionConfig {
                        session: id,
                        config: default_cfg,
                    });
                    self.start_agent(id, true);
                    if let Some(goal) = self.goals.get(&session).cloned() {
                        self.goals.insert(id, goal.clone());
                        self.emit(EngineEvent::SessionGoal {
                            session: id,
                            goal: Some(goal),
                        });
                    }
                    if parent_handoff_transcript.is_some()
                        || parent_source.is_some()
                        || parent_native.is_some()
                    {
                        let stores = (parent_source.is_none() && parent_native.is_some())
                            .then(|| self.stores(Some(parent_account)));
                        self.next_ticket += 1;
                        let ticket = self.next_ticket;
                        self.pending_switch_contexts
                            .insert(id, PendingSwitchContext::new(ticket));
                        self.tasks.spawn(async move {
                            let context = tokio::task::spawn_blocking(move || {
                                load_switch_account_context(
                                    parent_handoff_transcript,
                                    parent_source,
                                    parent_native,
                                    stores,
                                    parent_cutoff,
                                    fallback_context,
                                )
                            })
                            .await
                            .ok()
                            .flatten();
                            Job::SwitchAccountContext { ticket, context }
                        });
                    } else if let Some(context) = fallback_context {
                        self.resume_contexts
                            .insert(id, ResumeContext::account_switch(context));
                    }
                    self.notice(
                        NoticeLevel::Success,
                        format!("Switched to {name} in this workspace."),
                    );
                }
            }
            EngineCommand::SetGoal { session, goal } => {
                match &goal {
                    Some(g) => {
                        self.goals.insert(session, g.clone());
                    }
                    None => {
                        self.goals.remove(&session);
                    }
                }
                self.emit(EngineEvent::SessionGoal { session, goal });
            }
            EngineCommand::ImportSession {
                account,
                project,
                title,
                cwd,
                events,
                native_id,
                resume_context,
            } => {
                if self.profiles.get(account).is_none() {
                    return self.notice(NoticeLevel::Warning, "That account is unavailable.");
                }
                let imported_native = native_id.clone();
                let imported_context = resume_context
                    .then(|| compact_handoff_context(&events))
                    .flatten();
                let meta = SessionMeta {
                    id: SessionId::random(),
                    account,
                    project,
                    title,
                    cwd: cwd.clone(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                };
                let id = meta.id;
                self.sessions.insert(
                    id,
                    Entry {
                        meta: meta.clone(),
                        account,
                        native: native_id,
                        source: None,
                        fork: None,
                        history_cutoff: None,
                    },
                );
                if let Some(context) = imported_context {
                    self.resume_contexts
                        .insert(id, ResumeContext::machine_handoff(context));
                }
                self.emit(EngineEvent::SessionUpserted(meta));
                self.emit_prompt_commands(id);
                self.emit(EngineEvent::History {
                    session: id,
                    events,
                    complete: true,
                    base_seq: 0,
                    next_seq: 0,
                    cursor_hash: 0,
                    reset: true,
                    speculative_tail: false,
                    has_more: false,
                });
                if let Some(native_id) = imported_native
                    && let Some(record) = self.profiles.get(account)
                {
                    self.emit(EngineEvent::SessionBound {
                        session: id,
                        resume_session: history::session_id(&record.slug, &native_id),
                        native_id,
                    });
                }
            }
            EngineCommand::HandoffSession { .. } => {
                self.notice(
                    NoticeLevel::Warning,
                    "Session handoff requires a Hyperlattice distributed daemon.",
                );
            }
            EngineCommand::AddAccount {
                provider,
                label,
                method,
                value,
            } => self.add_account(provider, label, method, value),
            EngineCommand::RemoveAccount { account } => self.remove_account(account),
            EngineCommand::SignOut { account } => {
                let name = self.label(account);
                match accounts::sign_out(&self.profiles, account) {
                    Ok(true) => {
                        self.usage.entry(account).or_default().current = None;
                        if let Some(updated) = self.profiles.account(account, None) {
                            self.emit(EngineEvent::AccountUpserted(updated));
                        }
                        self.emit(EngineEvent::Usage {
                            account,
                            state: UsageState::SignedOut,
                        });
                        self.notice(NoticeLevel::Success, format!("Signed out of {name}."));
                    }
                    Ok(false) => self.notice(
                        NoticeLevel::Info,
                        format!("Sign out of {name} from its CLI or remove its profile folder."),
                    ),
                    Err(error) => self.notice(NoticeLevel::Warning, format!("{name}: {error}")),
                }
            }
            EngineCommand::RevertSession {
                session,
                turn,
                visible_turns,
                scope,
            } => self.revert_session(session, turn, visible_turns, scope),
            EngineCommand::ClearSession { session } => {
                self.clear_usage_resume(session);
                *self.history_generation.entry(session).or_insert(0) += 1;
                self.close_agent(session);
                self.steered.remove(&session);
                self.reverting.remove(&session);
                self.active_turns.remove(&session);
                self.cancel_worktree_setup(session);
                self.pending_replacements.remove(&session);
                if let Some(handoff) = self.handoffs.remove(&session) {
                    let _ = crate::handoff::update_inbox_record(
                        &self.data.join("handoffs/inbox"),
                        &handoff.id,
                        None,
                        Some(true),
                    );
                }
                self.resume_contexts.remove(&session);
                self.pending_switch_contexts.remove(&session);
                self.clear_turn_queue(session);
                if let Some(entry) = self.sessions.get_mut(&session) {
                    if let Some(native) = entry.native.take() {
                        self.cleared_native.insert(native.clone());
                        let _ = write_atomic(&cleared_native_path(&self.data, &native), &native);
                        if let Some(record) = self.profiles.get(entry.account) {
                            let key = (record.provider, native.clone());
                            if self.stored_configs.remove(&key).is_some() {
                                let _ = save_session_configs(&self.data, &self.stored_configs);
                            }
                        }
                        if entry.meta.archived {
                            for slot in &mut self.archive_order_runtime {
                                if *slot == ArchiveOrderEntry::Native(native.clone()) {
                                    *slot = ArchiveOrderEntry::Session(session);
                                }
                            }
                        }
                    }
                    entry.source = None;
                    entry.fork = None;
                    entry.history_cutoff = None;
                    entry.meta.title = DRAFT_TITLE.into();
                    let meta = entry.meta.clone();
                    self.emit(EngineEvent::SessionUpserted(meta));
                }
                self.emit(EngineEvent::SessionCleared { session });
            }
            EngineCommand::CompactSession {
                session,
                instructions,
            } => {
                self.clear_usage_resume(session);
                self.dispatch_or_queue(
                    session,
                    TurnQueueId::random(),
                    SessionControl::Compact { instructions },
                );
            }
            EngineCommand::SteerTurn {
                session,
                text,
                attachments,
            } => {
                self.clear_usage_resume(session);
                let control = SessionControl::Steer { text, attachments };
                if let Some(pending) = self.pending_switch_contexts.get_mut(&session) {
                    pending
                        .controls
                        .push_back(PendingSwitchControl::Dispatch(control));
                } else {
                    self.dispatch(session, control);
                }
            }
            EngineCommand::StartReview { session, target } => {
                self.clear_usage_resume(session);
                self.dispatch_or_queue(
                    session,
                    TurnQueueId::random(),
                    SessionControl::Review(target),
                );
            }
            EngineCommand::RenameSession { session, title } => {
                self.update(session, |meta| meta.title = title);
            }
            EngineCommand::ArchiveSession { session } => self.set_archived(session, true),
            EngineCommand::UnarchiveSession { session } => self.set_archived(session, false),
            EngineCommand::DeleteSession { session } => {
                self.close_agent(session);
                self.reverting.remove(&session);
                self.active_turns.remove(&session);
                self.cancel_worktree_setup(session);
                self.worktree_setups.remove(&session);
                let _ = std::fs::remove_file(
                    self.data
                        .join("worktree-setup")
                        .join(format!("{session}.log")),
                );
                self.pending_replacements.remove(&session);
                self.turn_queues.remove(&session);
                self.remove_persisted_usage_resume(session);
                if let Some(entry) = self.sessions.remove(&session) {
                    if let Some(handoff) = self.handoffs.remove(&session) {
                        let _ = crate::handoff::update_inbox_record(
                            &self.data.join("handoffs/inbox"),
                            &handoff.id,
                            None,
                            Some(true),
                        );
                    }
                    self.configs.remove(&session);
                    self.prune_archive_order_session(session);
                    self.cursor_warm_pending.remove(&session);
                    self.cursor_warming.remove(&session);
                    self.resume_contexts.remove(&session);
                    self.pending_switch_contexts.remove(&session);
                    self.emit(EngineEvent::SessionRemoved(session));
                    if entry.native.is_some() {
                        self.notice(
                            NoticeLevel::Info,
                            "Hidden from Hyperlattice. The CLI still keeps this session",
                        );
                    }
                }
            }
            EngineCommand::Prompt {
                session,
                text,
                attachments,
            } => {
                self.clear_usage_resume(session);
                let id = TurnQueueId::random();
                let control = SessionControl::Prompt { text, attachments };
                if let Some(pending) = self.pending_switch_contexts.get_mut(&session) {
                    pending
                        .controls
                        .push_back(PendingSwitchControl::DispatchOrQueue(id, control));
                } else {
                    self.dispatch_or_queue(session, id, control);
                }
            }
            EngineCommand::QueuePrompt {
                session,
                id,
                text,
                attachments,
            } => {
                self.clear_usage_resume(session);
                let control = SessionControl::Prompt { text, attachments };
                if let Some(pending) = self.pending_switch_contexts.get_mut(&session) {
                    pending
                        .controls
                        .push_back(PendingSwitchControl::QueuePrompt(id, control));
                } else if self.active_turns.contains(&session)
                    || self.worktree_setup_blocks_turns(session)
                {
                    self.enqueue_work(session, id, control);
                } else {
                    self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                    self.dispatch(session, control);
                }
            }
            EngineCommand::RemoveQueuedPrompt { session, id } => {
                self.remove_queued_work(session, id);
            }
            EngineCommand::MoveQueuedPrompt {
                session,
                id,
                position,
            } => {
                self.move_queued_work(session, id, position);
            }
            EngineCommand::SteerQueuedPrompt { session, id } => {
                self.steer_queued_work(session, id);
            }
            EngineCommand::EditQueuedPrompt {
                session,
                id,
                text,
                attachments,
            } => {
                self.edit_queued_work(session, id, text, attachments);
            }
            EngineCommand::SpliceQueuedPromptAttachments {
                session,
                id,
                text,
                start,
                remove,
                insert,
            } => {
                self.splice_queued_work_attachments(session, id, text, start, remove, insert);
            }
            EngineCommand::CancelWorktreeSetup { session } => {
                self.cancel_worktree_setup(session);
            }
            EngineCommand::OpenInCli { session } => {
                self.close_agent(session);
                self.launch(session, None);
            }
            EngineCommand::RefreshPromptCommands { session } => self.emit_prompt_commands(session),
            EngineCommand::LoadHistory { session } => self.load_history(session, None),
            EngineCommand::SyncFrom {
                session,
                after,
                limit,
                tool_content,
                complete,
            } => {
                self.load_history_inner(
                    session,
                    HistoryLoadOptions {
                        truncate_turn: None,
                        query: None,
                        cache_events: true,
                        tool_content,
                        prompt_commands: false,
                        complete,
                        after: Some(after),
                        limit,
                        before: None,
                    },
                );
            }
            EngineCommand::SyncBefore {
                session,
                before_seq,
                after,
                limit,
                tool_content,
                complete,
            } => {
                self.load_history_inner(
                    session,
                    HistoryLoadOptions {
                        truncate_turn: None,
                        query: None,
                        cache_events: true,
                        tool_content,
                        prompt_commands: false,
                        complete,
                        after: Some(after),
                        limit,
                        before: Some((before_seq, limit as usize)),
                    },
                );
            }
            EngineCommand::LoadHistoryComplete { session } => {
                self.load_history_inner(
                    session,
                    HistoryLoadOptions {
                        truncate_turn: None,
                        query: None,
                        cache_events: true,
                        tool_content: true,
                        prompt_commands: false,
                        complete: true,
                        after: None,
                        limit: 0,
                        before: None,
                    },
                );
            }
            EngineCommand::LoadHistoryUncached {
                session,
                tool_content,
            } => {
                self.load_history_inner(
                    session,
                    HistoryLoadOptions {
                        truncate_turn: None,
                        query: None,
                        cache_events: false,
                        tool_content,
                        prompt_commands: false,
                        complete: true,
                        after: None,
                        limit: 0,
                        before: None,
                    },
                );
            }
            EngineCommand::LoadHistoryBatch {
                sessions,
                tool_content,
            } => self.load_history_batch(sessions, tool_content),
            EngineCommand::LoadHistoryPrefilter { session, query } => {
                self.load_history_prefilter(session, query);
            }
            EngineCommand::CountHistoryBatch {
                sessions,
                query,
                jobs,
            } => self.count_history_batch(sessions, query, jobs),
            EngineCommand::SearchHistory { query, limit } => self.search_history(query, limit),
            EngineCommand::LaunchEnded { id, success } => self.launch_ended(id, success),
            EngineCommand::RefreshTokenSpend { account } => self.tally(account),
            EngineCommand::RefreshUsage { account } => {
                let ids: Vec<AccountId> = self
                    .profiles
                    .accounts()
                    .iter()
                    .map(|record| record.id)
                    .filter(|&id| account.is_none_or(|wanted| wanted == id))
                    .collect();
                for id in ids {
                    self.refresh(id);
                }
            }
            EngineCommand::RefreshMcp { account } => {
                let cwd = self
                    .projects
                    .values()
                    .next()
                    .map(|project| project.root.clone());
                let records: Vec<(AccountId, ProviderId, Option<PathBuf>)> = self
                    .profiles
                    .accounts()
                    .iter()
                    .filter(|record| account.is_none_or(|wanted| wanted == record.id))
                    .map(|record| {
                        let config = match record.provider {
                            ProviderId::Claude => self.profiles.claude_store(record.id),
                            ProviderId::Codex => self.profiles.codex_store(record.id),
                            ProviderId::Cursor => dirs::home_dir().map(|home| home.join(".cursor")),
                            ProviderId::Devin => None,
                        };
                        (record.id, record.provider, config)
                    })
                    .collect();
                for (id, provider, config) in records {
                    let servers = read_mcp_servers(provider, cwd.as_deref(), config.as_deref());
                    self.emit(EngineEvent::McpStatus {
                        account: id,
                        servers,
                    });
                }
            }
            EngineCommand::ReconnectMcp { account, server } => {
                self.notice(
                    NoticeLevel::Info,
                    format!("Open the session in CLI to reconnect MCP server {server}."),
                );
                let _ = account;
            }
            EngineCommand::SetSessionConfig { session, setting } => {
                let config = self.configs.entry(session).or_default();
                match &setting {
                    SessionSetting::Model(value) => config.model = Some(value.clone()),
                    SessionSetting::Effort(value) => config.effort = Some(value.clone()),
                    SessionSetting::ClearModel => config.model = None,
                    SessionSetting::ClearEffort => config.effort = None,
                    SessionSetting::Mode(value) => config.mode = Some(value.clone()),
                    SessionSetting::Permission(value) => config.permission = Some(value.clone()),
                    SessionSetting::Fast(value) => config.fast = *value,
                    SessionSetting::UsageResume(reset) => config.usage_resume_reset = *reset,
                }
                let config = config.clone();
                let usage_resume = match &setting {
                    SessionSetting::UsageResume(reset) => Some(*reset),
                    _ => None,
                };
                self.emit(EngineEvent::SessionConfig { session, config });
                self.persist_session_config(session);
                if let Some(reset) = usage_resume {
                    if let Some(reset) = reset {
                        self.persist_usage_resume(session, reset, None);
                    } else {
                        self.remove_persisted_usage_resume(session);
                    }
                } else {
                    self.forward(session, SessionControl::SetSetting(setting));
                }
            }
            EngineCommand::SignIn {
                account,
                method,
                value,
            } => {
                if self.profiles.get(account).is_some() {
                    self.sign_in(account, method, value, false);
                }
            }
            EngineCommand::CancelTurn { session } => {
                self.clear_usage_resume(session);
                self.cancel_turn_queue(session);
                self.forward(session, SessionControl::Cancel);
            }
            EngineCommand::RespondPermission {
                session,
                request,
                option,
            } => {
                self.forward(
                    session,
                    SessionControl::RespondPermission { request, option },
                );
            }
            EngineCommand::RespondQuestion {
                session,
                request,
                answers,
            } => {
                self.forward(
                    session,
                    SessionControl::RespondQuestion { request, answers },
                );
            }
            EngineCommand::RespondPlan {
                session,
                request,
                decision,
            } => {
                self.forward(session, SessionControl::RespondPlan { request, decision });
            }
            EngineCommand::StopSubagent { .. } | EngineCommand::Shutdown => {}
        }
    }

    fn restore_revert(&mut self, session: SessionId) {
        if let Some(pending) = self.reverting.remove(&session)
            && let Some(entry) = self.sessions.get_mut(&session)
        {
            entry.native = Some(pending.thread_id);
            entry.fork = None;
            entry.history_cutoff = None;
        }
    }

    fn revert_session(
        &mut self,
        session: SessionId,
        turn: usize,
        visible_turns: usize,
        scope: RevertScope,
    ) {
        if scope != RevertScope::ConversationOnly {
            return self.notice(
                NoticeLevel::Info,
                "File rewind is unavailable because there is no verified code checkpoint.",
            );
        }
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        let account = entry.account;
        let cwd = entry.meta.cwd.clone();
        let native = entry.native.clone();
        let mut source = entry.source.clone();
        if self.provider_of(account) != Some(ProviderId::Codex) {
            return self.notice(
                NoticeLevel::Info,
                "This provider cannot rewind a chat in place yet.",
            );
        }
        if self.steered.contains(&session) {
            return self.notice(
                NoticeLevel::Info,
                "Checkpoint rewind is unavailable after steering this chat.",
            );
        }
        let Some(native_id) = native else {
            return self.notice(
                NoticeLevel::Info,
                "There are no provider checkpoints to rewind to yet.",
            );
        };
        if let Some(found) = history::scan(&self.stores(Some(account)))
            .into_iter()
            .find(|found| found.native_id == native_id)
            .map(|found| found.source)
        {
            source = Some(found);
        }
        let Some(source) = source else {
            return self.notice(
                NoticeLevel::Warning,
                "This chat does not expose a readable native checkpoint yet.",
            );
        };
        let Ok((turns, user_messages)) = history::turn_ids(&source) else {
            return self.notice(
                NoticeLevel::Warning,
                "This chat does not expose readable native checkpoints yet.",
            );
        };
        if turns.len() != user_messages {
            return self.notice(
                NoticeLevel::Info,
                "Checkpoint rewind is unavailable after steering this chat.",
            );
        }
        if user_messages != visible_turns {
            return self.notice(
                NoticeLevel::Info,
                "Checkpoint rewind is unavailable because this long chat is shown truncated.",
            );
        }
        let Some(before_turn_id) = turns.get(turn).cloned() else {
            return self.notice(
                NoticeLevel::Warning,
                "This chat does not expose a native checkpoint for that turn yet.",
            );
        };
        self.close_agent(session);
        let fork = ForkLaunch {
            thread_id: native_id,
            before_turn_id: Some(before_turn_id),
        };
        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.native = None;
            entry.source = Some(source);
            entry.fork = Some(fork.clone());
            entry.history_cutoff = Some(turn);
        }
        self.reverting.insert(
            session,
            PendingRevert {
                thread_id: fork.thread_id.clone(),
                turn,
            },
        );
        if let Some(handle) = self.spawn_agent(session, account, cwd, None, Some(fork), false) {
            self.agents.insert(session, handle);
        } else {
            self.restore_revert(session);
        }
    }

    fn fork_session(&mut self, session: SessionId, at_turn: Option<usize>, kind: &str) {
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        let account = entry.account;
        let meta = entry.meta.clone();
        let native = entry.native.clone();
        let pending_fork = entry.fork.clone();
        let mut source = entry.source.clone();
        let provider = self.provider_of(account);
        if matches!(provider, Some(ProviderId::Devin | ProviderId::Cursor)) {
            return self.notice(
                NoticeLevel::Info,
                "This provider cannot fork chats in place yet.",
            );
        }
        if at_turn.is_some() && self.steered.contains(&session) {
            return self.notice(
                NoticeLevel::Info,
                "Checkpoint forks are unavailable after steering this chat.",
            );
        }
        if provider == Some(ProviderId::Codex)
            && let Some(native_id) = native.as_deref()
            && let Some(refreshed) = history::scan(&self.stores(Some(account)))
                .into_iter()
                .find(|found| found.native_id == native_id)
                .map(|found| found.source)
        {
            source = Some(refreshed);
            if let Some(entry) = self.sessions.get_mut(&session) {
                entry.source = source.clone();
            }
        }
        let before_turn_id = match (provider, at_turn, native.as_deref()) {
            (_, Some(_), None) => {
                return self.notice(
                    NoticeLevel::Info,
                    "There are no provider checkpoints to fork from yet.",
                );
            }
            (Some(ProviderId::Codex), Some(turn), Some(_)) => {
                let (turns, user_messages) = source
                    .as_ref()
                    .and_then(|source| history::turn_ids(source).ok())
                    .unwrap_or_default();
                if turns.len() != user_messages {
                    return self.notice(
                        NoticeLevel::Info,
                        "Checkpoint forks are unavailable after steering this chat.",
                    );
                }
                let Some(id) = turns.get(turn).cloned() else {
                    return self.notice(
                        NoticeLevel::Warning,
                        "This chat does not expose a native checkpoint for that turn yet.",
                    );
                };
                Some(id)
            }
            (Some(ProviderId::Codex), None, _) => None,
            (_, Some(_), Some(_)) => {
                return self.notice(
                    NoticeLevel::Info,
                    "This provider cannot fork at an earlier checkpoint yet.",
                );
            }
            (_, None, _) => None,
        };
        let forked = SessionMeta {
            id: SessionId::random(),
            title: format!("{} ({kind})", meta.title),
            updated_at: Utc::now(),
            parent: Some(session),
            ..meta
        };
        let id = forked.id;
        let cwd = forked.cwd.clone();
        let fork = native
            .clone()
            .map(|thread_id| ForkLaunch {
                thread_id,
                before_turn_id,
            })
            .or(pending_fork);
        self.sessions.insert(
            id,
            Entry {
                meta: forked.clone(),
                account,
                native: None,
                source,
                fork: fork.clone(),
                history_cutoff: at_turn,
            },
        );
        let mut config = self.configs.get(&session).cloned().unwrap_or_default();
        config.usage_resume_reset = None;
        self.configs.insert(id, config.clone());
        self.emit(EngineEvent::SessionUpserted(forked));
        self.emit(EngineEvent::SessionConfig {
            session: id,
            config,
        });
        if let Some(goal) = self.goals.get(&session).cloned() {
            self.goals.insert(id, goal.clone());
            self.emit(EngineEvent::SessionGoal {
                session: id,
                goal: Some(goal),
            });
        }
        self.load_history(id, at_turn);
        if fork.is_some()
            && let Some(handle) = self.spawn_agent(id, account, cwd, None, fork, false)
        {
            self.agents.insert(id, handle);
        }
    }

    fn emit_prompt_commands(&mut self, session: SessionId) {
        if let Some(entry) = self.sessions.get(&session) {
            let cwd = entry.meta.cwd.clone();
            self.tasks.spawn(async move {
                let commands = tokio::task::spawn_blocking(move || prompt_commands(&cwd))
                    .await
                    .unwrap_or_default();
                Job::PromptCommands(session, commands)
            });
        }
    }

    fn load_history(&mut self, session: SessionId, truncate_turn: Option<usize>) {
        self.load_history_inner(
            session,
            HistoryLoadOptions {
                truncate_turn,
                query: None,
                cache_events: true,
                tool_content: true,
                prompt_commands: true,
                complete: false,
                after: None,
                limit: 0,
                before: None,
            },
        );
    }

    fn load_history_prefilter(&mut self, session: SessionId, query: String) {
        self.load_history_inner(
            session,
            HistoryLoadOptions {
                truncate_turn: None,
                query: Some(query),
                cache_events: true,
                tool_content: true,
                prompt_commands: true,
                complete: false,
                after: None,
                limit: 0,
                before: None,
            },
        );
    }

    fn load_history_inner(&mut self, session: SessionId, options: HistoryLoadOptions) {
        let HistoryLoadOptions {
            truncate_turn,
            query,
            cache_events,
            tool_content,
            prompt_commands,
            complete,
            after,
            limit,
            before,
        } = options;
        if prompt_commands {
            self.emit_prompt_commands(session);
        }
        let generation = if after.is_some() {
            *self.history_generation.entry(session).or_insert(0)
        } else {
            let generation = self.history_generation.entry(session).or_insert(0);
            *generation += 1;
            self.cursor_warm_pending.remove(&session);
            self.history_tail_fingerprints.remove(&session);
            *generation
        };
        match self.sessions.get(&session).map(|entry| {
            (
                entry.source.clone(),
                entry.history_cutoff,
                self.handoffs
                    .get(&session)
                    .map(|handoff| handoff.transcript.clone()),
            )
        }) {
            Some((_, _, Some(transcript))) => {
                self.tasks.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        crate::handoff::parse_transcript_events(&transcript).map(|events| {
                            history::HistoryPage {
                                base_seq: 0,
                                events,
                                next_seq: 0,
                                cursor_hash: 0,
                                reset: true,
                                speculative_tail: false,
                                has_more: false,
                            }
                        })
                    })
                    .await
                    .unwrap_or_else(|_| Err("Could not read the handoff transcript".into()));
                    Job::History(session, generation, result, complete)
                });
            }
            Some((Some(source), cutoff, None)) => {
                let cutoff = truncate_turn.or(cutoff);
                let cache_dir = self.data.join("history-events");
                self.tasks.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        let cache_lag =
                            history::cached_events_lag(&source, &cache_dir, tool_content);
                        let cache_fresh = cache_lag == Some(0);
                        let cache_close =
                            cache_lag.is_some_and(|lag| lag <= MAX_INLINE_JOURNAL_CATCHUP_BYTES);
                        let skip = !cache_fresh
                            && query.as_deref().is_some_and(|query| {
                                let path = match &source {
                                    Source::Codex(path) | Source::Claude(path) => Some(path),
                                    Source::Devin { .. } | Source::Cursor { .. } => None,
                                };
                                path.and_then(|path| history::ascii_file_may_contain(path, query))
                                    == Some(false)
                            });
                        if skip {
                            Ok(history::HistoryPage {
                                base_seq: 0,
                                events: Vec::new(),
                                next_seq: 0,
                                cursor_hash: 0,
                                reset: true,
                                speculative_tail: false,
                                has_more: false,
                            })
                        } else if cache_close && !complete && after.is_none() && before.is_none() {
                            match history::ensure_history_tail_page(
                                &source,
                                &cache_dir,
                                tool_content,
                            ) {
                                Ok(Some(page)) => Ok(page),
                                Ok(None) => {
                                    let events = if tool_content {
                                        history::load(&source)
                                    } else {
                                        history::load_without_tool_outputs(&source)
                                    };
                                    events.map(|events| history::HistoryPage {
                                        base_seq: 0,
                                        events,
                                        next_seq: 0,
                                        cursor_hash: 0,
                                        reset: true,
                                        speculative_tail: false,
                                        has_more: false,
                                    })
                                }
                                Err(error) => Err(error),
                            }
                        } else if cache_fresh || (cache_events && (complete || after.is_some())) {
                            if let (Some(after), Some((before_seq, limit))) = (after, before) {
                                history::load_cached_range_page(
                                    &source,
                                    &cache_dir,
                                    tool_content,
                                    after,
                                    before_seq,
                                    limit,
                                )
                            } else if let Some(after) = after {
                                history::load_cached_forward_page(
                                    &source,
                                    &cache_dir,
                                    tool_content,
                                    after,
                                    limit,
                                )
                            } else {
                                history::load_cached_page(&source, &cache_dir, tool_content, after)
                            }
                        } else {
                            let events = if complete {
                                history::load_complete(&source, tool_content)
                            } else if tool_content {
                                history::load(&source)
                            } else {
                                history::load_without_tool_outputs(&source)
                            };
                            events.map(|events| history::HistoryPage {
                                base_seq: 0,
                                events,
                                next_seq: 0,
                                cursor_hash: 0,
                                reset: true,
                                speculative_tail: false,
                                has_more: false,
                            })
                        }
                    })
                    .await
                    .unwrap_or_else(|_| Err("Could not read the session".into()))
                    .map(|mut page| {
                        if let Some(turn) = cutoff {
                            page.events = history::truncate(&page.events, turn);
                            page.base_seq = 0;
                            page.next_seq = 0;
                            page.cursor_hash = 0;
                            page.reset = true;
                            page.speculative_tail = false;
                        }
                        if !complete && before.is_none() && (after.is_none() || page.reset) {
                            page = history::bounded_history_page(page);
                        }
                        page
                    });
                    Job::History(session, generation, result, complete)
                });
            }
            Some((None, _, None)) => {
                let journal_supported = self.sessions.get(&session).is_some_and(|entry| {
                    matches!(
                        self.provider_of(entry.account),
                        Some(ProviderId::Codex | ProviderId::Claude)
                    )
                });
                if journal_supported {
                    self.cursor_warm_pending.insert(session, generation);
                }
                self.emit(EngineEvent::History {
                    session,
                    events: Vec::new(),
                    complete: true,
                    base_seq: 0,
                    next_seq: 0,
                    cursor_hash: 0,
                    reset: true,
                    speculative_tail: false,
                    has_more: false,
                });
            }
            None => {}
        }
    }

    fn load_history_batch(&mut self, sessions: Vec<SessionId>, tool_content: bool) {
        let items: Vec<_> = sessions
            .into_iter()
            .filter_map(|session| {
                let entry = self.sessions.get(&session)?;
                Some((session, entry.source.clone(), entry.history_cutoff))
            })
            .collect();
        let cache_dir = self.data.join("history-events");
        let events = self.events.clone();
        self.tasks.spawn(async move {
            tokio::task::spawn_blocking(move || {
                use rayon::prelude::*;
                items.into_par_iter().for_each(
                    |(session, source, cutoff): (SessionId, Option<Source>, Option<usize>)| {
                        let result = source.map_or_else(
                            || Ok(Vec::new()),
                            |source| {
                                if history::cached_events_fresh(&source, &cache_dir, tool_content) {
                                    history::load_cached_complete(&source, &cache_dir, tool_content)
                                } else {
                                    history::load_complete(&source, tool_content)
                                }
                            },
                        );
                        let result = result.map(|events| {
                            cutoff
                                .map(|turn| history::truncate(&events, turn))
                                .unwrap_or(events)
                        });
                        let event = match result {
                            Ok(events) => EngineEvent::History {
                                session,
                                events,
                                complete: true,
                                base_seq: 0,
                                next_seq: 0,
                                cursor_hash: 0,
                                reset: true,
                                speculative_tail: false,
                                has_more: false,
                            },
                            Err(error) => EngineEvent::HistoryError { session, error },
                        };
                        let _ = events.send(event);
                    },
                );
            })
            .await
            .unwrap_or_default();
            Job::HistoryBatchComplete
        });
    }

    fn count_history_batch(&mut self, sessions: Vec<SessionId>, query: String, jobs: usize) {
        let items: Vec<_> = sessions
            .into_iter()
            .filter_map(|session| {
                let entry = self.sessions.get(&session)?;
                Some((session, entry.source.clone(), entry.history_cutoff))
            })
            .collect();
        let cache_root = self.data.clone();
        let fallback_session = items.first().map(|(session, _, _)| *session);
        self.tasks.spawn(async move {
            let results = tokio::task::spawn_blocking(move || {
                let count =
                    |(session, source, cutoff): (SessionId, Option<Source>, Option<usize>)| {
                        let result = source.map_or(Ok(0), |source| {
                            history::count_matches_cached(&source, &cache_root, &query, cutoff)
                        });
                        (session, result)
                    };
                if jobs <= 1 || items.len() <= 1 {
                    return items.into_iter().map(count).collect();
                }
                let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(jobs).build() else {
                    return items.into_iter().map(count).collect();
                };
                use rayon::prelude::*;
                pool.install(|| items.into_par_iter().map(count).collect())
            })
            .await
            .unwrap_or_else(|_| {
                fallback_session
                    .map(|session| vec![(session, Err("Could not read the session".into()))])
                    .unwrap_or_default()
            });
            Job::HistoryCounts(results)
        });
    }

    fn next_id(&mut self) -> u64 {
        self.next_ticket += 1;
        self.next_ticket
    }

    fn forward(&self, session: SessionId, control: SessionControl) {
        if let Some(handle) = self.agents.get(&session) {
            let _ = handle.send(control);
        }
    }

    fn close_agent(&mut self, session: SessionId) {
        if let Some(handle) = self.agents.remove(&session) {
            let _ = handle.send(SessionControl::Close);
        }
    }

    fn close_all_agents(&mut self) {
        for (_, handle) in self.agents.drain() {
            let _ = handle.send(SessionControl::Close);
        }
    }

    fn try_dispatch(
        &mut self,
        session: SessionId,
        mut control: SessionControl,
    ) -> Result<(), SessionControl> {
        let user_message = match &control {
            SessionControl::Prompt { text, .. } | SessionControl::Steer { text, .. } => {
                Some(text.clone())
            }
            _ => None,
        };
        let carries_prompt = matches!(
            control,
            SessionControl::Prompt { .. } | SessionControl::Steer { .. }
        );
        let mut handoff_wrapped = false;
        if carries_prompt
            && let Some(context) = self
                .handoffs
                .get_mut(&session)
                .and_then(|handoff| handoff.context.take())
        {
            handoff_wrapped = true;
            control = match control {
                SessionControl::Prompt { text, attachments } => SessionControl::Prompt {
                    text: prompt_with_handoff_context(&context, text),
                    attachments,
                },
                SessionControl::Steer { text, attachments } => SessionControl::Steer {
                    text: prompt_with_handoff_context(&context, text),
                    attachments,
                },
                other => other,
            };
        }
        let starts_turn = matches!(
            control,
            SessionControl::Prompt { .. }
                | SessionControl::Steer { .. }
                | SessionControl::Compact { .. }
                | SessionControl::Review(_)
        );
        if starts_turn && self.worktree_setup_blocks_turns(session) {
            return Err(control);
        }
        let prompt = match &control {
            SessionControl::Prompt { text, attachments }
            | SessionControl::Steer { text, attachments } => {
                if text.trim().is_empty() && attachments.is_empty() {
                    return Err(control);
                }
                Some(text.as_str())
            }
            _ => None,
        };
        if matches!(control, SessionControl::Steer { .. }) {
            self.steered.insert(session);
        }
        let Some(entry) = self.sessions.get_mut(&session) else {
            return Err(control);
        };
        if entry.meta.title == DRAFT_TITLE
            && let Some(title) = prompt.and_then(first_line_title)
        {
            entry.meta.title = title;
        }
        entry.meta.updated_at = Utc::now();
        let meta = entry.meta.clone();
        let account = entry.account;
        let cwd = entry.meta.cwd.clone();
        let native_id = entry.native.clone();
        let fork = entry.fork.clone();
        let control = match control {
            SessionControl::Prompt { text, attachments } if !handoff_wrapped => {
                match self.resume_contexts.remove(&session) {
                    Some(context) => SessionControl::Prompt {
                        text: prompt_with_resume_context(&context, text),
                        attachments,
                    },
                    None => SessionControl::Prompt { text, attachments },
                }
            }
            SessionControl::Steer { text, attachments } if !handoff_wrapped => {
                match self.resume_contexts.remove(&session) {
                    Some(context) => SessionControl::Steer {
                        text: prompt_with_resume_context(&context, text),
                        attachments,
                    },
                    None => SessionControl::Steer { text, attachments },
                }
            }
            control => control,
        };
        self.emit(EngineEvent::SessionUpserted(meta));
        self.emit(EngineEvent::SessionStatus {
            session,
            status: SessionStatus::Running,
        });
        let control = match self.agents.remove(&session) {
            Some(handle) => match handle.send(control) {
                Ok(()) => {
                    self.agents.insert(session, handle);
                    if starts_turn {
                        self.active_turns.insert(session);
                    }
                    if let Some(text) = user_message {
                        self.emit(EngineEvent::Agent {
                            session,
                            event: AgentEvent::UserMessage(text),
                        });
                    }
                    return Ok(());
                }
                Err(error) => error.0,
            },
            None => control,
        };
        if let Some(handle) = self.spawn_agent(session, account, cwd, native_id, fork, false) {
            let sent = match handle.send(control) {
                Ok(()) => true,
                Err(error) => {
                    let control = error.0;
                    self.agents.insert(session, handle);
                    return Err(control);
                }
            };
            self.agents.insert(session, handle);
            if sent && starts_turn {
                self.active_turns.insert(session);
            }
            if sent && let Some(text) = user_message {
                self.emit(EngineEvent::Agent {
                    session,
                    event: AgentEvent::UserMessage(text),
                });
            }
            return Ok(());
        }
        Err(control)
    }

    fn dispatch(&mut self, session: SessionId, control: SessionControl) -> bool {
        self.try_dispatch(session, control).is_ok()
    }

    fn dispatch_or_queue(
        &mut self,
        session: SessionId,
        id: TurnQueueId,
        control: SessionControl,
    ) -> bool {
        let queueable = matches!(
            control,
            SessionControl::Prompt { .. }
                | SessionControl::Compact { .. }
                | SessionControl::Review(_)
        );
        if queueable
            && (self.active_turns.contains(&session) || self.worktree_setup_blocks_turns(session))
        {
            self.enqueue_work(session, id, control);
            true
        } else {
            self.dispatch(session, control)
        }
    }

    fn usage_resume_storage_id(&self, session: SessionId) -> SessionId {
        self.sessions
            .get(&session)
            .and_then(|entry| {
                let native = entry.native.as_ref()?;
                let account = self.profiles.get(entry.account)?;
                Some(history::session_id(&account.slug, native))
            })
            .unwrap_or(session)
    }

    fn usage_resume_keys(&self, session: SessionId) -> HashSet<SessionId> {
        let mut keys = HashSet::from([session]);
        keys.insert(self.usage_resume_storage_id(session));
        keys
    }

    fn usage_resume_session(&self, key: SessionId) -> Option<SessionId> {
        if self.sessions.contains_key(&key) {
            return Some(key);
        }
        self.sessions.iter().find_map(|(session, entry)| {
            let native = entry.native.as_ref()?;
            let account = self.profiles.get(entry.account)?;
            (history::session_id(&account.slug, native) == key).then_some(*session)
        })
    }

    fn resolve_usage_resume_configs(&mut self) {
        let keys: Vec<_> = self
            .configs
            .iter()
            .filter_map(|(session, config)| config.usage_resume_reset.map(|_| *session))
            .collect();
        for key in keys {
            if self.sessions.contains_key(&key) {
                continue;
            }
            let Some(session) = self.usage_resume_session(key) else {
                continue;
            };
            if let Some(mut stored) = self.configs.remove(&key)
                && let Some(reset) = stored.usage_resume_reset.take()
            {
                self.configs
                    .entry(session)
                    .or_default()
                    .usage_resume_reset
                    .get_or_insert(reset);
            }
        }
    }

    fn persist_usage_resume(
        &self,
        session: SessionId,
        reset: DateTime<Utc>,
        replaced: Option<SessionId>,
    ) {
        let storage = self.usage_resume_storage_id(session);
        let mut keys = self.usage_resume_keys(session);
        if let Some(replaced) = replaced {
            keys.insert(replaced);
        }
        update_usage_resumes(&self.data, &keys, Some((storage, reset)));
    }

    fn remove_persisted_usage_resume(&self, session: SessionId) {
        let keys = self.usage_resume_keys(session);
        update_usage_resumes(&self.data, &keys, None);
    }

    fn clear_usage_resume_in_memory(&mut self, session: SessionId) {
        let Some(config) = self.configs.get_mut(&session) else {
            return;
        };
        if config.usage_resume_reset.take().is_some() {
            let config = config.clone();
            self.emit(EngineEvent::SessionConfig { session, config });
        }
    }

    fn clear_usage_resume(&mut self, session: SessionId) {
        self.clear_usage_resume_in_memory(session);
        self.remove_persisted_usage_resume(session);
    }

    fn claim_due_usage_resumes(
        &mut self,
        now: DateTime<Utc>,
    ) -> (Vec<(SessionId, SessionId)>, Vec<SessionId>) {
        let Ok(_lock) = lock_usage_resumes(&self.data) else {
            return (Vec::new(), Vec::new());
        };
        let Ok(records) = read_usage_resumes(&self.data) else {
            return (Vec::new(), Vec::new());
        };
        let record_keys: HashSet<_> = records.iter().map(|(key, _)| *key).collect();
        let stale: Vec<_> = self
            .configs
            .iter()
            .filter_map(|(session, config)| {
                config.usage_resume_reset?;
                let storage = self.usage_resume_storage_id(*session);
                (!record_keys.contains(&storage) && !record_keys.contains(session))
                    .then_some(*session)
            })
            .collect();
        let mut remaining = Vec::new();
        let mut claimed = Vec::new();
        for (key, reset) in records {
            if reset <= now
                && let Some(session) = self.usage_resume_session(key)
            {
                claimed.push((key, session));
            } else {
                remaining.push((key, reset));
            }
        }
        if remaining.len() != record_keys.len()
            && write_usage_resumes(&self.data, remaining).is_err()
        {
            return (Vec::new(), stale);
        }
        (claimed, stale)
    }

    fn fire_usage_resumes(&mut self) {
        // Keep archive state consistent with the schedule claim. This is the
        // only code path that holds both locks, so no reverse ordering exists.
        let Ok(_archive_lock) = lock_archived(&self.profiles.data) else {
            return;
        };
        let Ok(persisted_archived) = read_archived(&self.profiles.data) else {
            return;
        };
        let (claimed, stale) = self.claim_due_usage_resumes(Utc::now());
        for session in stale {
            self.clear_usage_resume_in_memory(session);
        }
        for (key, session) in claimed {
            self.clear_usage_resume_in_memory(key);
            if key != session {
                self.clear_usage_resume_in_memory(session);
            }
            let archived = self.sessions.get(&session).is_some_and(|entry| {
                entry.native.as_ref().map_or_else(
                    || entry.meta.archived,
                    |native| persisted_archived.contains(native),
                )
            });
            if !archived
                && self.dispatch_or_queue(
                    session,
                    TurnQueueId::random(),
                    SessionControl::Prompt {
                        text: "Continue where you left off.".into(),
                        attachments: Vec::new(),
                    },
                )
            {
                self.notice(
                    NoticeLevel::Info,
                    "Resumed a usage-limited chat after its reset.",
                );
            }
        }
    }

    fn save_options(&self) {
        let saved: Vec<SavedOptions> = self
            .capabilities
            .iter()
            .map(|(account, caps)| SavedOptions {
                account: *account,
                models: caps.models.clone(),
                modes: caps.modes.clone(),
                efforts: caps.efforts.clone(),
            })
            .collect();
        if let Ok(text) = serde_json::to_string_pretty(&saved)
            && std::fs::create_dir_all(&self.profiles.data).is_ok()
        {
            let _ = write_atomic(&self.profiles.data.join(OPTIONS_FILE), &text);
        }
    }

    fn worktree_setup_blocks_turns(&self, session: SessionId) -> bool {
        self.worktree_setups
            .get(&session)
            .is_some_and(|state| !state.concurrent)
    }

    fn cancel_worktree_setup(&mut self, session: SessionId) {
        if let Some(state) = self.worktree_setups.get_mut(&session) {
            state.cancelled = true;
            let _ = state.cancel.send(true);
        }
    }

    fn cancel_all_worktree_setups(&mut self) {
        let sessions: Vec<SessionId> = self.worktree_setups.keys().copied().collect();
        for session in sessions {
            self.cancel_worktree_setup(session);
        }
    }

    fn start_worktree_setup(&mut self, session: SessionId, script: WorktreeSetupScript) {
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        self.worktree_setups.insert(
            session,
            WorktreeSetupState {
                name: script.name.clone(),
                concurrent: script.concurrent,
                cancel,
                cancelled: false,
            },
        );
        self.notice(
            NoticeLevel::Info,
            format!("Running worktree setup script \"{}\"", script.name),
        );
        let log_path = self
            .data
            .join("worktree-setup")
            .join(format!("{session}.log"));
        let cwd = self
            .sessions
            .get(&session)
            .map(|entry| entry.meta.cwd.clone());
        let Some(cwd) = cwd else {
            self.worktree_setups.remove(&session);
            return;
        };
        self.tasks.spawn(async move {
            let result = run_worktree_setup_script(script, cwd, log_path, cancelled).await;
            Job::WorktreeSetup { session, result }
        });
    }

    fn start_agent(&mut self, session: SessionId, warm: bool) {
        if self
            .agents
            .get(&session)
            .is_some_and(|handle| !handle.is_closed())
        {
            return;
        }
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        let (account, cwd, native_id, fork) = (
            entry.account,
            entry.meta.cwd.clone(),
            entry.native.clone(),
            entry.fork.clone(),
        );
        if let Some(handle) = self.spawn_agent(session, account, cwd, native_id, fork, warm) {
            self.agents.insert(session, handle);
        }
    }

    fn spawn_agent(
        &self,
        session: SessionId,
        account: AccountId,
        cwd: PathBuf,
        native_id: Option<String>,
        fork: Option<ForkLaunch>,
        warm: bool,
    ) -> Option<AgentHandle> {
        let provider = self.provider_of(account)?;
        let (label, handshake, acp_auth_method) = match provider {
            ProviderId::Codex => ("Codex", Duration::from_secs(60), None),
            ProviderId::Claude => ("Claude Code", Duration::from_secs(600), None),
            ProviderId::Devin => ("Devin", Duration::from_secs(60), None),
            ProviderId::Cursor => ("Cursor", Duration::from_secs(60), Some("cursor_login")),
        };
        let spec = LaunchSpec {
            session,
            account,
            label,
            handshake,
            cwd,
            native_id,
            fork,
            config: self.configs.get(&session).cloned().unwrap_or_default(),
            command: agent_command(&self.profiles, account, provider),
            acp_auth_method,
            warm,
        };
        let connector = self.connector.clone();
        let (events, notices) = (self.events.clone(), self.agent_notices.clone());
        Some(match provider {
            ProviderId::Codex => codex_app::spawn_session(spec, connector, events, notices),
            ProviderId::Claude | ProviderId::Devin | ProviderId::Cursor => {
                acp::spawn_session(spec, connector, events, notices)
            }
        })
    }

    fn handle_notice(&mut self, notice: SessionNotice) {
        match notice {
            SessionNotice::Bound { session, native_id } => self.notice_bound(session, native_id),
            SessionNotice::Title { session, title } => self.notice_title(session, title),
            SessionNotice::Capabilities {
                account,
                models,
                modes,
                efforts,
                slash_commands,
            } => self.notice_capabilities(account, models, modes, efforts, slash_commands),
            SessionNotice::ModeChanged { session, mode } => self.notice_mode(session, mode),
            SessionNotice::ModelChanged { session, model } => self.notice_model(session, model),
            SessionNotice::TurnFinished { session, account } => {
                self.notice_turn_finished(session, account)
            }
            SessionNotice::StartupCancelled { session } => self.notice_startup_cancelled(session),
            SessionNotice::Disconnected { session } => self.notice_disconnected(session),
            SessionNotice::EffortChanged { session, effort } => self.notice_effort(session, effort),
        }
    }

    fn notice_bound(&mut self, session: SessionId, native_id: String) {
        let replaced_resume = self.reverting.get(&session).and_then(|pending| {
            let entry = self.sessions.get(&session)?;
            let account = self.profiles.get(entry.account)?;
            Some(history::session_id(&account.slug, &pending.thread_id))
        });
        let mut archived = None;
        let mut bound = None;
        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.native = Some(native_id.clone());
            entry.fork = None;
            let account = entry.account;
            archived = entry.meta.archived.then(|| native_id.clone());
            if let Some(record) = self.profiles.get(account) {
                bound = Some(history::session_id(&record.slug, &native_id));
            }
            if account != AccountSlot::DevinMain.id()
                && account != AccountSlot::CursorMain.id()
                && let Some(record) = self.profiles.get(account)
            {
                self.owners.insert(native_id.clone(), record.slug.clone());
                if let Ok(text) = toml::to_string(&self.owners) {
                    let _ = write_atomic(&self.profiles.data.join(OWNERS_FILE), &text);
                }
            }
        }
        if let Some(reset) = self
            .configs
            .get(&session)
            .and_then(|config| config.usage_resume_reset)
        {
            self.persist_usage_resume(session, reset, replaced_resume);
        }
        if let Some(resume_session) = bound {
            self.emit(EngineEvent::SessionBound {
                session,
                native_id: native_id.clone(),
                resume_session,
            });
        }
        if bound.is_some() {
            self.persist_session_config(session);
        }
        if let Some(native) = archived {
            for slot in &mut self.archive_order_runtime {
                if *slot == ArchiveOrderEntry::Session(session) {
                    *slot = ArchiveOrderEntry::Native(native.clone());
                }
            }
            self.remember_archived(native, true);
            self.sync_native_archived_flags(None);
            self.reconcile_archive_order();
            self.emit_archive_order();
        }
        if let Some(pending) = self.reverting.remove(&session) {
            if let Some(entry) = self.sessions.get(&session) {
                self.superseded
                    .insert((entry.account, pending.thread_id), session);
            }
            self.emit(EngineEvent::SessionReverted {
                session,
                turn: pending.turn,
            });
            self.notice(
                NoticeLevel::Success,
                "Rewound the conversation at the checkpoint; files are unchanged.",
            );
        }
    }

    fn notice_title(&mut self, session: SessionId, title: String) {
        if !title.trim().is_empty() {
            self.update(session, |meta| meta.title = title);
        }
    }

    fn notice_capabilities(
        &mut self,
        account: AccountId,
        models: Option<Vec<ModelInfo>>,
        modes: Option<Vec<ModeInfo>>,
        efforts: Option<Vec<String>>,
        slash_commands: Option<Vec<SlashCommand>>,
    ) {
        let provider = self.provider_of(account).unwrap_or(ProviderId::Devin);
        let caps = self
            .capabilities
            .entry(account)
            .or_insert_with(|| capabilities(provider));
        let mut changed = false;
        if let Some(models) = models
            && !models.is_empty()
            && caps.models != models
        {
            caps.models = models;
            changed = true;
        }
        if let Some(modes) = modes
            && !modes.is_empty()
            && caps.modes != modes
        {
            caps.modes = modes;
            changed = true;
        }
        if let Some(efforts) = efforts
            && !efforts.is_empty()
            && caps.efforts != efforts
        {
            caps.efforts = efforts;
            changed = true;
        }
        if let Some(commands) = slash_commands
            && caps.slash_commands != commands
        {
            caps.slash_commands = commands;
            changed = true;
        }
        if changed {
            let updated = caps.clone();
            self.emit(EngineEvent::Capabilities {
                account,
                capabilities: updated,
            });
            self.save_options();
        }
    }

    fn restore_session_config(&mut self, session: SessionId) {
        let current = self.configs.get(&session).cloned().unwrap_or_default();
        let reset = current.usage_resume_reset;
        if current
            != (SessionConfig {
                usage_resume_reset: reset,
                ..Default::default()
            })
        {
            return;
        }
        let Some(key) = self.session_config_key(session) else {
            return;
        };
        if let Some(mut config) = self.stored_configs.get(&key).cloned() {
            config.usage_resume_reset = reset;
            self.configs.insert(session, config);
        }
    }

    fn session_config_key(&self, session: SessionId) -> Option<SessionConfigKey> {
        let entry = self.sessions.get(&session)?;
        let native = entry.native.clone()?;
        let provider = self.profiles.get(entry.account)?.provider;
        Some((provider, native))
    }

    fn persist_session_config(&mut self, session: SessionId) {
        let Some(key) = self.session_config_key(session) else {
            return;
        };
        let mut config = self.configs.get(&session).cloned().unwrap_or_default();
        // Resume deadlines have their own storage and cancellation lifecycle.
        config.usage_resume_reset = None;
        let changed = if config == SessionConfig::default() {
            self.stored_configs.remove(&key).is_some()
        } else if self.stored_configs.get(&key) == Some(&config) {
            false
        } else {
            self.stored_configs.insert(key, config);
            true
        };
        if changed {
            let _ = save_session_configs(&self.data, &self.stored_configs);
        }
    }

    fn notice_mode(&mut self, session: SessionId, mode: String) {
        let config = self.configs.entry(session).or_default();
        if config.mode.as_deref() != Some(mode.as_str()) {
            config.mode = Some(mode);
            let config = config.clone();
            self.emit(EngineEvent::SessionConfig { session, config });
            self.persist_session_config(session);
        }
    }

    fn notice_model(&mut self, session: SessionId, model: String) {
        let config = self.configs.entry(session).or_default();
        if config.model.as_deref() != Some(model.as_str()) {
            config.model = Some(model);
            let config = config.clone();
            self.emit(EngineEvent::SessionConfig { session, config });
            self.persist_session_config(session);
        }
    }

    fn finish_pending_replacement(&mut self, session: SessionId) -> Option<SessionId> {
        let (item, started) = self.pending_replacements.remove(&session)?;
        let replacement = item.session_id();
        self.resolve(&mut vec![item], session, started);
        (!self.sessions.contains_key(&session) && self.sessions.contains_key(&replacement))
            .then_some(replacement)
    }

    fn notice_turn_finished(&mut self, session: SessionId, account: AccountId) {
        self.active_turns.remove(&session);
        let session = self.finish_pending_replacement(session).unwrap_or(session);
        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.meta.updated_at = Utc::now();
            let meta = entry.meta.clone();
            self.emit(EngineEvent::SessionUpserted(meta));
        }
        self.start_next_queued(session);
        self.rescan(account, None);
        self.refresh(account);
    }

    fn notice_startup_cancelled(&mut self, session: SessionId) {
        self.active_turns.remove(&session);
        let session = self.finish_pending_replacement(session).unwrap_or(session);
        self.cancel_turn_queue(session);
        if self
            .agents
            .get(&session)
            .is_some_and(|handle| handle.is_closed())
        {
            self.agents.remove(&session);
        }
        self.restore_revert(session);
    }

    fn notice_disconnected(&mut self, session: SessionId) {
        self.active_turns.remove(&session);
        let session = self.finish_pending_replacement(session).unwrap_or(session);
        self.cancel_turn_queue(session);
        if self
            .agents
            .get(&session)
            .is_some_and(|handle| handle.is_closed())
        {
            self.agents.remove(&session);
        }
        if self.reverting.contains_key(&session) {
            self.restore_revert(session);
            self.notice(
                NoticeLevel::Warning,
                "The provider could not rewind the chat; the original conversation was restored.",
            );
        } else if self
            .sessions
            .get(&session)
            .is_some_and(|entry| entry.native.is_none() && entry.fork.is_some())
        {
            self.sessions.remove(&session);
            self.prune_archive_order_session(session);
            self.configs.remove(&session);
            self.goals.remove(&session);
            self.steered.remove(&session);
            self.emit(EngineEvent::SessionRemoved(session));
            self.notice(
                NoticeLevel::Warning,
                "The provider could not create the forked chat.",
            );
        }
    }

    fn notice_effort(&mut self, session: SessionId, effort: String) {
        let config = self.configs.entry(session).or_default();
        if config.effort.as_deref() != Some(effort.as_str()) {
            config.effort = Some(effort);
            let config = config.clone();
            self.emit(EngineEvent::SessionConfig { session, config });
            self.persist_session_config(session);
        }
    }

    fn launch(&mut self, session: SessionId, prompt: Option<String>) {
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        let prompt = prompt.filter(|text| !text.trim().is_empty());
        if entry.native.is_none() && entry.fork.is_some() {
            return self.notice(
                NoticeLevel::Info,
                "The forked chat has not connected to its provider yet.",
            );
        }
        let Some(mut launch) = native_session(
            &self.profiles,
            entry.account,
            entry.native.as_deref(),
            prompt.as_deref(),
        ) else {
            return self.notice(NoticeLevel::Warning, "That account is unavailable.");
        };
        launch.cwd = Some(entry.meta.cwd.clone()).filter(|cwd| cwd.is_dir());
        launch.id = self.next_id();
        self.launches.insert(
            launch.id,
            Pending::Session {
                session,
                started: Utc::now(),
            },
        );
        self.emit(EngineEvent::SessionStatus {
            session,
            status: SessionStatus::Running,
        });
        self.emit(EngineEvent::Launch(launch));
    }

    fn launch_ended(&mut self, id: u64, success: bool) {
        match self.launches.remove(&id) {
            Some(Pending::Session { session, started }) => {
                self.emit(EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::Idle,
                });
                let Some(account) = self.sessions.get(&session).map(|entry| entry.account) else {
                    return;
                };
                if !success {
                    self.notice(
                        NoticeLevel::Warning,
                        format!("{} exited with an error", self.label(account)),
                    );
                }
                self.rescan(account, Some((session, started)));
                self.refresh(account);
            }
            Some(Pending::Login { account, swap }) => {
                let moved = swap.map(|swap| finish_swap(&swap));
                match moved {
                    Some(Err(error)) => self.notice(
                        NoticeLevel::Warning,
                        format!("{}: {error}", self.label(account)),
                    ),
                    Some(Ok(())) | None if success => self.notice(
                        NoticeLevel::Success,
                        format!("{} signed in. Checking status", self.label(account)),
                    ),
                    _ => self.notice(
                        NoticeLevel::Warning,
                        format!("{} sign-in did not finish", self.label(account)),
                    ),
                }
                if let Some(updated) = self.profiles.account(account, None) {
                    self.emit(EngineEvent::AccountUpserted(updated));
                }
                self.usage.entry(account).or_default().current = None;
                self.refresh(account);
                self.rescan(account, None);
            }
            None => {}
        }
    }

    fn rescan(&mut self, account: AccountId, after: Option<(SessionId, DateTime<Utc>)>) {
        let stores = self.stores(Some(account));
        let cache = self.data.join("history-scan");
        self.tasks.spawn(async move {
            let found = tokio::task::spawn_blocking(move || history::scan_cached(&stores, &cache))
                .await
                .unwrap_or_default();
            Job::Rescan { found, after }
        });
        self.tally(Some(account));
    }

    fn search_history(&mut self, query: String, limit: usize) {
        let stores = self.stores(None);
        let cache = self.data.join("history-scan");
        let mut index = std::mem::take(&mut self.search_index);
        let allowed: HashSet<SessionId> = self.sessions.keys().copied().collect();
        self.tasks.spawn(async move {
            let search_query = query.clone();
            let result = tokio::task::spawn_blocking(move || {
                let found = history::scan_cached(&stores, &cache);
                index.refresh(&found);
                let mut hits = index.search(&search_query, limit.min(500));
                hits.retain(|hit| allowed.contains(&hit.session));
                (index, hits)
            })
            .await;
            let (index, hits) =
                result.unwrap_or_else(|_| (history::search::SearchIndex::new(), Vec::new()));
            Job::Search {
                query,
                index: Box::new(index),
                hits,
            }
        });
    }

    fn tally(&mut self, account: Option<AccountId>) {
        let stores = self.stores(account);
        let ledger = std::sync::Arc::clone(&self.ledger);
        let cache = self.data.join("token-spend.json");
        self.tasks.spawn(async move {
            let spend = tokio::task::spawn_blocking(move || {
                let mut ledger = ledger.lock().unwrap_or_else(|poisoned| {
                    let mut ledger = poisoned.into_inner();
                    *ledger = spend::Ledger::default();
                    ledger
                });
                let (spend, changed) = ledger.tally_scoped(&stores, Utc::now(), account.is_none());
                if changed {
                    ledger.save(&cache);
                }
                spend
            })
            .await
            .unwrap_or_default();
            Job::Spend(spend)
        });
    }

    fn resolve(&mut self, found: &mut Vec<Found>, session: SessionId, started: DateTime<Utc>) {
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        if let Some(native) = entry.native.clone() {
            if let Some(index) = found.iter().position(|item| item.native_id == native) {
                let item = found.remove(index);
                self.upsert(item);
            }
            return self.load_history(session, None);
        }
        let (account, cwd) = (entry.account, entry.meta.cwd.clone());
        let Some(target_ref) = self.account_ref(account) else {
            return;
        };
        let candidate = found
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.account.provider == target_ref.provider
                    && same_dir(&item.cwd, &cwd)
                    && item.updated_at >= started - ChronoDuration::seconds(10)
                    && !self.cleared_native.contains(&item.native_id)
                    && !self
                        .sessions
                        .contains_key(&history::session_id(&target_ref.slug, &item.native_id))
            })
            .max_by_key(|(_, item)| item.updated_at)
            .map(|(index, _)| index);
        let Some(index) = candidate else {
            return;
        };
        if self.active_turns.contains(&session) {
            let item = found.remove(index);
            self.pending_replacements.insert(session, (item, started));
            return;
        }
        let mut item = found.remove(index);
        if item.account.id != target_ref.id {
            self.owners
                .insert(item.native_id.clone(), target_ref.slug.clone());
            if let Ok(text) = toml::to_string(&self.owners) {
                let _ = write_atomic(&self.profiles.data.join(OWNERS_FILE), &text);
            }
            item.account = target_ref;
        }
        if self.cleared_native.contains(&item.native_id) {
            return;
        }
        let (meta, new_project, _) = self.insert(item, false);
        let native_id = self
            .sessions
            .get(&meta.id)
            .and_then(|entry| entry.native.clone());
        if new_project && let Some(project) = self.projects.get(&meta.project) {
            self.emit(EngineEvent::ProjectUpserted(project.clone()));
        }
        self.remove_persisted_usage_resume(session);
        self.sessions.remove(&session);
        self.cursor_warm_pending.remove(&session);
        self.cursor_warming.remove(&session);
        let queued = self.turn_queues.remove(&session);
        let id = meta.id;
        let migrated_queue = queued.is_some();
        if let Some(queue) = queued {
            self.turn_queues.insert(id, queue);
        }
        self.close_agent(session);
        self.active_turns.remove(&session);
        if let Some(handoff) = self.handoffs.remove(&session) {
            self.handoffs.insert(id, handoff);
        }
        if let Some(generation) = self.history_generation.remove(&session) {
            self.history_generation.insert(id, generation);
        }
        self.history_tail_fingerprints.remove(&session);
        let mut replacement_config = None;
        if let Some(mut config) = self.configs.remove(&session) {
            if config.usage_resume_reset.take().is_some() {
                replacement_config = Some(config.clone());
            }
            self.configs.insert(id, config);
        }
        if let Some(goal) = self.goals.remove(&session) {
            self.goals.insert(id, goal);
        }
        if self.steered.remove(&session) {
            self.steered.insert(id);
        }
        if let Some(reverting) = self.reverting.remove(&session) {
            self.reverting.insert(id, reverting);
        }
        if let Some(context) = self.resume_contexts.remove(&session) {
            self.resume_contexts.insert(id, context);
        }
        if let Some(pending) = self.pending_switch_contexts.remove(&session) {
            self.pending_switch_contexts.insert(id, pending);
        }
        if meta.archived {
            let replacement = native_id
                .as_ref()
                .filter(|native| self.archived.contains(native))
                .cloned()
                .map(ArchiveOrderEntry::Native)
                .unwrap_or(ArchiveOrderEntry::Session(id));
            if let Some(position) = self
                .archive_order_runtime
                .iter()
                .position(|known| *known == ArchiveOrderEntry::Session(session))
            {
                self.archive_order_runtime[position] = replacement;
            }
        } else {
            self.prune_archive_order_session(session);
        }
        self.emit(EngineEvent::SessionReplaced {
            old: session,
            new: meta,
        });
        if let Some(config) = replacement_config {
            self.emit(EngineEvent::SessionConfig {
                session: id,
                config,
            });
        }
        self.emit_archive_order();
        if let Some(native_id) = native_id {
            self.emit(EngineEvent::SessionBound {
                session: id,
                native_id,
                resume_session: id,
            });
        }
        if migrated_queue {
            self.emit_turn_queue(id);
        }
        self.load_history(id, None);
    }

    fn add_account(
        &mut self,
        provider: ProviderId,
        label: String,
        method: LoginMethod,
        value: Option<String>,
    ) {
        if method == LoginMethod::Folder {
            let path = expand_home_path(value.as_deref().unwrap_or_default());
            let home = match accounts::check_home(provider, &path) {
                Ok(home) => home,
                Err(error) => {
                    return self.notice(
                        NoticeLevel::Warning,
                        format!("{}: {error}", provider.name()),
                    );
                }
            };
            let record = match self.profiles.add(provider, label, Some(home.clone())) {
                Ok(record) => record,
                Err(error) => {
                    return self.notice(
                        NoticeLevel::Error,
                        format!("Could not save account: {error}"),
                    );
                }
            };
            self.register_account(record.id, provider, checking());
            self.notice(
                NoticeLevel::Success,
                format!("Added {} using {}", self.label(record.id), home.display()),
            );
            self.refresh(record.id);
            self.rescan(record.id, None);
            return;
        }
        if method == LoginMethod::Token
            && value.as_deref().is_none_or(|token| token.trim().is_empty())
        {
            return self.notice(NoticeLevel::Warning, "Paste a key or token first");
        }
        let record = match self.profiles.add(provider, label, None) {
            Ok(record) => record,
            Err(error) => {
                return self.notice(
                    NoticeLevel::Error,
                    format!("Could not create account: {error}"),
                );
            }
        };
        let initial_state = if method == LoginMethod::Token {
            UsageState::Unavailable("Verifying key…".into())
        } else {
            UsageState::Unavailable("Signing in…".into())
        };
        self.register_account(record.id, provider, initial_state);
        self.sign_in(record.id, method, value, method == LoginMethod::Token);
    }

    fn register_account(&mut self, account: AccountId, provider: ProviderId, usage: UsageState) {
        let caps = capabilities(provider);
        self.capabilities.insert(account, caps.clone());
        if let Some(meta) = self.profiles.account(account, None) {
            self.emit(EngineEvent::AccountUpserted(meta));
        }
        self.emit(EngineEvent::Capabilities {
            account,
            capabilities: caps,
        });
        self.emit(EngineEvent::Usage {
            account,
            state: usage,
        });
    }

    fn remove_account(&mut self, account: AccountId) {
        let name = self.label(account);
        let sessions_to_close: Vec<SessionId> = self
            .sessions
            .iter()
            .filter(|(_, entry)| entry.account == account)
            .map(|(&id, _)| id)
            .collect();
        for session in sessions_to_close {
            self.close_agent(session);
        }
        match self.profiles.remove(account) {
            Ok(Some(_)) => {
                if self.signing_in == Some(account) {
                    self.signing_in = None;
                }
                self.usage.remove(&account);
                self.capabilities.remove(&account);
                self.emit(EngineEvent::AccountRemoved(account));
                self.notice(
                    NoticeLevel::Success,
                    format!("Removed {name}. Local profile files were kept."),
                );
            }
            Ok(None) => self.notice(
                NoticeLevel::Info,
                format!("{name} is a built-in account. Sign out instead."),
            ),
            Err(error) => self.notice(
                NoticeLevel::Error,
                format!("Could not remove {name}: {error}"),
            ),
        }
    }

    fn sign_in(
        &mut self,
        account: AccountId,
        method: LoginMethod,
        value: Option<String>,
        rollback_on_err: bool,
    ) {
        let Some(provider) = self.provider_of(account) else {
            return;
        };
        let label = self.label(account);
        match method {
            LoginMethod::Browser if matches!(provider, ProviderId::Claude | ProviderId::Cursor) => {
                match native_login(&self.profiles, account, false) {
                    Ok((mut launch, swap)) => {
                        launch.id = self.next_id();
                        self.launches
                            .insert(launch.id, Pending::Login { account, swap });
                        self.emit(EngineEvent::Launch(launch));
                    }
                    Err(error) => self.notice(NoticeLevel::Warning, format!("{label}: {error}")),
                }
            }
            LoginMethod::Browser => {
                if self.signing_in.is_some() {
                    return self.notice(NoticeLevel::Info, "Finish the open sign-in first");
                }
                self.signing_in = Some(account);
                self.usage.entry(account).or_default().pending = None;
                self.emit(EngineEvent::Usage {
                    account,
                    state: UsageState::Unavailable("Signing in…".into()),
                });
                let profiles = self.profiles.clone();
                let events = self.events.clone();
                let link: accounts::Link = Box::new(move |url| {
                    let _ = events.send(EngineEvent::LoginLink { account, url });
                });
                self.tasks.spawn(async move {
                    Job::Login(
                        account,
                        rollback_on_err,
                        accounts::sign_in(&profiles, account, link).await,
                    )
                });
            }
            LoginMethod::Acp => {
                if self.signing_in.is_some() {
                    return self.notice(NoticeLevel::Info, "Finish the open sign-in first");
                }
                self.signing_in = Some(account);
                self.usage.entry(account).or_default().pending = None;
                self.emit(EngineEvent::Usage {
                    account,
                    state: UsageState::Unavailable("Signing in via ACP…".into()),
                });
                self.notice(
                    NoticeLevel::Info,
                    format!("Starting ACP sign-in for {label}. Complete login in your browser."),
                );
                let profiles = self.profiles.clone();
                self.tasks.spawn(async move {
                    Job::Login(
                        account,
                        rollback_on_err,
                        accounts::acp_sign_in(&profiles, account).await,
                    )
                });
            }
            LoginMethod::Terminal => match native_login(&self.profiles, account, true) {
                Ok((mut launch, swap)) => {
                    launch.id = self.next_id();
                    self.launches
                        .insert(launch.id, Pending::Login { account, swap });
                    self.emit(EngineEvent::Launch(launch));
                }
                Err(error) => self.notice(NoticeLevel::Warning, format!("{label}: {error}")),
            },
            LoginMethod::Token => {
                let Some(token) = value.filter(|token| !token.trim().is_empty()) else {
                    return self.notice(NoticeLevel::Warning, "Paste a key or token first");
                };
                let profiles = self.profiles.clone();
                self.usage.entry(account).or_default().pending = None;
                self.emit(EngineEvent::Usage {
                    account,
                    state: UsageState::Unavailable("Verifying key…".into()),
                });
                self.tasks.spawn(async move {
                    Job::Login(
                        account,
                        rollback_on_err,
                        accounts::save_token(&profiles, account, &token).await,
                    )
                });
            }
            LoginMethod::Folder => {
                let path = expand_home_path(value.as_deref().unwrap_or_default());
                let checked = accounts::check_home(provider, &path);
                match checked.map(|home| self.profiles.set_home(account, home)) {
                    Ok(Ok(())) => {
                        self.notice(
                            NoticeLevel::Success,
                            format!("{label} now uses {}", path.display()),
                        );
                        if let Some(updated) = self.profiles.account(account, None) {
                            self.emit(EngineEvent::AccountUpserted(updated));
                        }
                        self.usage.entry(account).or_default().current = None;
                        self.refresh(account);
                        self.rescan(account, None);
                    }
                    Ok(Err(error)) => self.notice(
                        NoticeLevel::Error,
                        format!("Could not save the folder: {error}"),
                    ),
                    Err(error) => self.notice(NoticeLevel::Warning, format!("{label}: {error}")),
                }
            }
        }
    }

    fn recover_devin_swap(&self) {
        let Some(cli) = accounts::devin_cli_credentials() else {
            return;
        };
        let backup = cli.with_file_name(DEVIN_BACKUP);
        if !backup.exists() {
            return;
        }
        let owner = cli.with_file_name(DEVIN_SWAP_OWNER);
        if devin_swap_owner_alive(&owner) {
            return;
        }
        let _ = std::fs::remove_file(&owner);
        if cli.exists() {
            self.notice(
                NoticeLevel::Warning,
                format!(
                    "A Devin sign-in did not finish. Your earlier login is saved in {}",
                    backup.display()
                ),
            );
        } else if std::fs::rename(&backup, &cli).is_ok() {
            self.notice(
                NoticeLevel::Info,
                "Restored your Devin CLI login after an unfinished sign-in",
            );
        }
    }

    fn refresh(&mut self, account: AccountId) {
        if self.profiles.get(account).is_none() {
            return;
        }
        let state = self.usage.entry(account).or_default();
        if state.pending.is_some() || self.signing_in == Some(account) {
            return;
        }
        let profiles = self.profiles.clone();
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        state.pending = Some(ticket);
        self.tasks.spawn(async move {
            Job::Reading(account, ticket, accounts::read(&profiles, account).await)
        });
    }

    fn warm_history_cursor(&mut self, session: SessionId) {
        let Some(generation) = self.cursor_warm_pending.get(&session).copied() else {
            return;
        };
        if self.history_generation.get(&session).copied() != Some(generation) {
            self.cursor_warm_pending.remove(&session);
            return;
        }
        if self.cursor_warming.contains(&session) {
            return;
        }
        let Some(source) = self
            .sessions
            .get(&session)
            .and_then(|entry| entry.source.clone())
        else {
            return;
        };
        self.cursor_warming.insert(session);
        let cache_dir = self.data.join("history-events");
        self.tasks.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                history::ensure_history_tail_page(&source, &cache_dir, true)
            })
            .await
            .unwrap_or_else(|_| Err("Could not read the session".into()));
            Job::HistoryCursorWarm(session, generation, result)
        });
    }

    fn complete(&mut self, job: Job) {
        match job {
            Job::Login(account, rollback_on_err, result) => {
                if self.signing_in == Some(account) {
                    self.signing_in = None;
                }
                let label = self.label(account);
                match result {
                    Ok(()) => {
                        self.usage.entry(account).or_default().current = None;
                        if let Some(updated) = self.profiles.account(account, None) {
                            self.emit(EngineEvent::AccountUpserted(updated));
                        }
                        self.emit(EngineEvent::Usage {
                            account,
                            state: checking(),
                        });
                        self.notice(NoticeLevel::Success, format!("{label} signed in"));
                        self.refresh(account);
                        self.rescan(account, None);
                    }
                    Err(error) => {
                        if rollback_on_err && self.profiles.remove(account).ok().flatten().is_some()
                        {
                            self.usage.remove(&account);
                            self.capabilities.remove(&account);
                            self.emit(EngineEvent::AccountRemoved(account));
                        } else {
                            self.refresh(account);
                        }
                        self.notice(NoticeLevel::Warning, format!("{label}: {error}"));
                    }
                }
            }
            Job::History(session, generation, result, complete) => {
                if self.history_generation.get(&session).copied() != Some(generation) {
                    return;
                }
                let warm_cursor =
                    !complete && result.as_ref().is_ok_and(|page| page.cursor_hash == 0);
                let warm_fingerprint = warm_cursor
                    .then(|| {
                        result
                            .as_ref()
                            .ok()
                            .map(|page| history_tail_fingerprint(&page.events))
                    })
                    .flatten();
                match result {
                    Ok(page) => self.emit(EngineEvent::History {
                        session,
                        events: page.events,
                        complete: complete
                            || (!page.has_more && page.base_seq == 0 && page.cursor_hash != 0),
                        base_seq: page.base_seq,
                        next_seq: page.next_seq,
                        cursor_hash: page.cursor_hash,
                        reset: page.reset,
                        speculative_tail: page.speculative_tail,
                        has_more: page.has_more,
                    }),
                    Err(error) => {
                        self.emit(EngineEvent::HistoryError {
                            session,
                            error: error.clone(),
                        });
                        self.notice(NoticeLevel::Warning, error);
                    }
                }
                if warm_cursor {
                    if let Some(fingerprint) = warm_fingerprint {
                        self.history_tail_fingerprints.insert(session, fingerprint);
                    }
                    self.cursor_warm_pending.insert(session, generation);
                    self.warm_history_cursor(session);
                }
            }
            Job::HistoryCursorWarm(session, generation, result) => {
                self.cursor_warming.remove(&session);
                if self.cursor_warm_pending.get(&session).copied() == Some(generation) {
                    self.cursor_warm_pending.remove(&session);
                }
                let expected_fingerprint = self.history_tail_fingerprints.remove(&session);
                if self.history_generation.get(&session).copied() == Some(generation)
                    && let Ok(Some(page)) = result
                {
                    let unchanged = expected_fingerprint.is_some_and(|fingerprint| {
                        fingerprint == history_tail_fingerprint(&page.events)
                    });
                    self.emit(EngineEvent::History {
                        session,
                        events: if unchanged { Vec::new() } else { page.events },
                        complete: page.base_seq == 0 && page.cursor_hash != 0,
                        base_seq: page.base_seq,
                        next_seq: page.next_seq,
                        cursor_hash: page.cursor_hash,
                        reset: !unchanged,
                        speculative_tail: page.speculative_tail,
                        has_more: false,
                    });
                }
            }
            Job::HistoryBatchComplete => {}
            Job::HistoryCounts(results) => {
                let mut counts = Vec::new();
                let mut errors = Vec::new();
                for (session, result) in results {
                    match result {
                        Ok(matches) => counts.push((session, matches)),
                        Err(error) => errors.push((session, error)),
                    }
                }
                self.emit(EngineEvent::HistoryMatchCounts { counts, errors });
            }
            Job::PromptCommands(session, commands) => {
                if self.sessions.contains_key(&session) {
                    self.emit(EngineEvent::PromptCommands { session, commands });
                }
            }
            Job::WorktreeSetup { session, result } => {
                let Some(state) = self.worktree_setups.remove(&session) else {
                    return;
                };
                if state.cancelled {
                    if self.sessions.contains_key(&session) {
                        self.start_next_queued(session);
                    }
                    return;
                }
                if !self.sessions.contains_key(&session) {
                    return;
                }
                match result {
                    Ok(()) => {
                        self.notice(
                            NoticeLevel::Success,
                            format!("Worktree setup script \"{}\" finished", state.name),
                        );
                        if !state.concurrent {
                            self.start_agent(session, true);
                            self.start_next_queued(session);
                        }
                    }
                    Err(error) => {
                        self.notice(
                            if state.concurrent {
                                NoticeLevel::Warning
                            } else {
                                NoticeLevel::Error
                            },
                            format!(
                                "Worktree setup script \"{}\" failed: {error}. Output is in {}",
                                state.name,
                                self.data
                                    .join("worktree-setup")
                                    .join(format!("{session}.log"))
                                    .display()
                            ),
                        );
                        if !state.concurrent {
                            self.emit(EngineEvent::SessionStatus {
                                session,
                                status: SessionStatus::Failed,
                            });
                            self.cancel_turn_queue(session);
                        }
                    }
                }
            }
            Job::SwitchAccountContext { ticket, context } => {
                let Some(session) = self
                    .pending_switch_contexts
                    .iter()
                    .find_map(|(&session, pending)| (pending.ticket == ticket).then_some(session))
                else {
                    return;
                };
                let Some(pending) = self.pending_switch_contexts.remove(&session) else {
                    return;
                };
                if !self.sessions.contains_key(&session) {
                    return;
                }
                if let Some(transcript) = context {
                    self.resume_contexts
                        .insert(session, ResumeContext::account_switch(transcript));
                }
                for work in pending.controls {
                    match work {
                        PendingSwitchControl::DispatchOrQueue(id, control) => {
                            self.dispatch_or_queue(session, id, control);
                        }
                        PendingSwitchControl::QueuePrompt(id, control) => {
                            if self.active_turns.contains(&session) {
                                self.enqueue_work(session, id, control);
                            } else {
                                self.emit_turn_queue_change(
                                    session,
                                    TurnQueueChange::Settled { id },
                                );
                                self.dispatch(session, control);
                            }
                        }
                        PendingSwitchControl::Dispatch(control) => {
                            self.dispatch(session, control);
                        }
                    }
                }
            }
            Job::Search { query, index, hits } => {
                self.search_index = *index;
                self.emit(EngineEvent::HistorySearch { query, hits });
            }
            Job::Spend(readings) => {
                for (account, spend) in readings {
                    if self.spend.insert(account, spend) != Some(spend) {
                        self.emit(EngineEvent::TokenSpend { account, spend });
                    }
                }
                self.emit(EngineEvent::TokenSpendComplete);
            }
            Job::Rescan { mut found, after } => {
                let previous_order = self.archive_order();
                self.cleared_native.extend(load_cleared_native(&self.data));
                let archived_refreshed = self.refresh_archived_from_disk();
                if let Some((session, started)) = after {
                    self.resolve(&mut found, session, started);
                }
                let mut any_archived_upsert = false;
                for item in found {
                    if self.upsert(item) {
                        any_archived_upsert = true;
                    }
                }
                let flags_changed = if archived_refreshed {
                    self.sync_native_archived_flags(None)
                } else {
                    false
                };
                if archived_refreshed || any_archived_upsert || flags_changed {
                    self.reconcile_archive_order();
                    let next_order = self.archive_order();
                    if any_archived_upsert || flags_changed || next_order != previous_order {
                        self.emit(EngineEvent::ArchiveOrder {
                            sessions: next_order,
                        });
                    }
                }
            }
            Job::Reading(account, ticket, result) => {
                if self.profiles.get(account).is_none() {
                    return;
                }
                let state = self.usage.entry(account).or_default();
                if state.pending != Some(ticket) {
                    return;
                }
                state.pending = None;
                let usage = match result {
                    Ok(reading) => {
                        let usage = if reading.windows.is_empty() {
                            UsageState::Unavailable("Connected · no quota".into())
                        } else {
                            UsageState::Fresh(reading.windows.clone())
                        };
                        state.current = Some((reading, Utc::now()));
                        usage
                    }
                    Err(error) => {
                        if matches!(error, Failure::SignedOut) {
                            state.current = None;
                        }
                        match &state.current {
                            Some((reading, as_of)) if !reading.windows.is_empty() => {
                                UsageState::Stale {
                                    windows: reading.windows.clone(),
                                    as_of: *as_of,
                                }
                            }
                            _ if matches!(error, Failure::SignedOut) => UsageState::SignedOut,
                            _ => UsageState::Unavailable(error.message().into()),
                        }
                    }
                };
                let identity = state
                    .current
                    .as_ref()
                    .and_then(|(reading, _)| reading.identity.clone());
                if let Some(updated) = self.profiles.account(account, identity) {
                    self.emit(EngineEvent::AccountUpserted(updated));
                }
                self.emit(EngineEvent::Usage {
                    account,
                    state: usage,
                });
            }
        }
    }
}

fn expand_home_path(text: &str) -> PathBuf {
    let text = text.trim().trim_matches('"');
    match (text.strip_prefix('~'), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest.trim_start_matches(['/', '\\'])),
        _ => PathBuf::from(text),
    }
}

fn read_mcp_servers(
    provider: ProviderId,
    cwd: Option<&Path>,
    config_dir: Option<&Path>,
) -> Vec<McpServerStatus> {
    let mut servers = Vec::new();
    let mut push_json_file = |path: &Path| {
        let Ok(text) = read_project_config(path) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(map) = value.get("mcpServers").and_then(|v| v.as_object()) else {
            return;
        };
        for (name, config) in map {
            if servers.iter().any(|s: &McpServerStatus| s.name == *name) {
                continue;
            }
            let transport = config
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| {
                    if config.get("url").is_some() {
                        "http"
                    } else {
                        "stdio"
                    }
                })
                .to_owned();
            servers.push(McpServerStatus {
                name: name.clone(),
                transport,
                state: McpState::Unverified,
                tools: Vec::new(),
            });
        }
    };
    if let Some(dir) = cwd {
        push_json_file(&dir.join(".mcp.json"));
    }
    match provider {
        ProviderId::Claude => {
            if let Some(config) = config_dir {
                if config.file_name().is_some_and(|name| name == ".claude") {
                    if let Some(home) = config.parent() {
                        push_json_file(&home.join(".claude.json"));
                    }
                } else {
                    push_json_file(&config.join(".claude.json"));
                }
                push_json_file(&config.join("settings.json"));
            }
        }
        ProviderId::Codex => {
            if let Some(config) = config_dir
                && let Ok(text) = read_project_config(&config.join("config.toml"))
                && let Ok(table) = text.parse::<toml::Table>()
                && let Some(mcp) = table.get("mcp_servers").and_then(|v| v.as_table())
            {
                for (name, entry) in mcp {
                    let transport = if entry.get("url").is_some() {
                        "http"
                    } else {
                        "stdio"
                    };
                    servers.push(McpServerStatus {
                        name: name.clone(),
                        transport: transport.into(),
                        state: McpState::Unverified,
                        tools: Vec::new(),
                    });
                }
            }
        }
        ProviderId::Cursor => {
            if let Some(dir) = cwd {
                push_json_file(&dir.join(".cursor").join("mcp.json"));
            }
            if let Some(config) = config_dir {
                push_json_file(&config.join("mcp.json"));
            }
        }
        ProviderId::Devin => {}
    }
    servers
}

fn codex_profile(
    profiles: &Profiles,
    account: AccountId,
    env: &mut Vec<(String, String)>,
    env_remove: &mut Vec<String>,
    args: &mut Vec<String>,
) {
    if !profiles.adopted(account)
        && let Some(dir) = profiles.directory(account)
    {
        env.push(("CODEX_HOME".into(), dir.to_string_lossy().into_owned()));
        env_remove.extend([
            "CODEX_API_KEY".into(),
            "OPENAI_API_KEY".into(),
            "CODEX_ACCESS_TOKEN".into(),
        ]);
        args.extend(["-c".into(), "cli_auth_credentials_store=\"file\"".into()]);
    }
}

fn claude_profile(
    profiles: &Profiles,
    account: AccountId,
    env: &mut Vec<(String, String)>,
    env_remove: &mut Vec<String>,
) {
    if !profiles.adopted(account)
        && let Some(dir) = profiles.directory(account)
    {
        env.push((
            "CLAUDE_CONFIG_DIR".into(),
            dir.to_string_lossy().into_owned(),
        ));
        if let Some(key) = profiles.claude_api_key(account) {
            env.push(("ANTHROPIC_API_KEY".into(), key));
        } else {
            env_remove.push("ANTHROPIC_API_KEY".into());
        }
    }
}

const CLAUDE_ACP: &str = "@agentclientprotocol/claude-agent-acp@0.109.1";

fn agent_command(
    profiles: &Profiles,
    account: AccountId,
    provider: ProviderId,
) -> Result<AgentCommand, String> {
    let mut command = AgentCommand::default();
    match provider {
        ProviderId::Codex => {
            let mut args = vec!["app-server".to_owned()];
            codex_profile(
                profiles,
                account,
                &mut command.env,
                &mut command.env_remove,
                &mut args,
            );
            command.programs.push(("codex".into(), args));
        }
        ProviderId::Claude => {
            claude_profile(profiles, account, &mut command.env, &mut command.env_remove);
            command.programs.extend([
                ("claude-agent-acp".into(), Vec::new()),
                ("npx".into(), vec!["-y".into(), CLAUDE_ACP.into()]),
            ]);
        }
        ProviderId::Devin => {
            let key = profiles.devin_key(account);
            if key.is_none() && !profiles.adopted(account) {
                return Err("Sign in to this Devin account before sending a message.".into());
            }
            command
                .env
                .extend(key.map(|key| ("WINDSURF_API_KEY".into(), key)));
            command.programs.push((
                "devin".into(),
                ["acp", "--process-model", "in-process"]
                    .map(str::to_owned)
                    .to_vec(),
            ));
        }
        ProviderId::Cursor => {
            let key = profiles.cursor_api_key(account);
            if key.is_none() && !profiles.adopted(account) {
                return Err("Sign in to this Cursor account before sending a message.".into());
            }
            if let Some(key) = key {
                command.env.push(("CURSOR_API_KEY".into(), key));
                command.env_remove.push("CURSOR_AUTH_TOKEN".into());
            }
            command
                .programs
                .push(("cursor-agent".into(), vec!["acp".into()]));
            command.programs.push(("agent".into(), vec!["acp".into()]));
        }
    }
    Ok(command)
}

pub fn native_session(
    profiles: &Profiles,
    account: AccountId,
    native: Option<&str>,
    prompt: Option<&str>,
) -> Option<NativeLaunch> {
    let record = profiles.get(account)?;
    let mut env = Vec::new();
    let mut env_remove = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let program = match record.provider {
        ProviderId::Codex => {
            codex_profile(profiles, account, &mut env, &mut env_remove, &mut args);
            if let Some(native) = native {
                args.extend(["resume".into(), native.into()]);
            }
            args.extend(prompt.map(str::to_owned));
            "codex"
        }
        ProviderId::Claude => {
            claude_profile(profiles, account, &mut env, &mut env_remove);
            if let Some(native) = native {
                args.extend(["--resume".into(), native.into()]);
            }
            args.extend(prompt.map(str::to_owned));
            "claude"
        }
        ProviderId::Devin => {
            if let Some(key) = profiles.devin_key(account) {
                env.push(("WINDSURF_API_KEY".into(), key));
                args.extend(["--process-model".into(), "in-process".into()]);
            }
            if let Some(native) = native {
                args.extend(["-r".into(), native.into()]);
            }
            if let Some(prompt) = prompt {
                args.extend(["--".into(), prompt.into()]);
            }
            "devin"
        }
        ProviderId::Cursor => {
            if let Some(key) = profiles.cursor_api_key(account) {
                env.push(("CURSOR_API_KEY".into(), key));
                env_remove.push("CURSOR_AUTH_TOKEN".into());
            }
            if let Some(native) = native {
                args.push(format!("--resume={native}"));
            }
            args.extend(prompt.map(str::to_owned));
            accounts::cursor::resolve_cli_program()
        }
    };
    Some(NativeLaunch {
        id: 0,
        title: profiles.account(account, None)?.display_name(),
        program: program.into(),
        args,
        env,
        env_remove,
        cwd: None,
    })
}

fn native_login(
    profiles: &Profiles,
    account: AccountId,
    interactive_cli: bool,
) -> Result<(NativeLaunch, Option<Swap>), String> {
    let record = profiles
        .get(account)
        .ok_or_else(|| "Account not found".to_owned())?;
    let mut env = Vec::new();
    let mut env_remove = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let mut swap = None;
    let program = match record.provider {
        ProviderId::Codex => {
            if !profiles.adopted(account)
                && let Some(dir) = profiles.directory(account)
            {
                std::fs::create_dir_all(&dir)
                    .map_err(|error| format!("Could not create the profile: {error}"))?;
            }
            codex_profile(profiles, account, &mut env, &mut env_remove, &mut args);
            args.extend(["login".into(), "--device-auth".into()]);
            "codex"
        }
        ProviderId::Claude => {
            let dir = profiles
                .target_directory(account)
                .ok_or_else(|| "Could not resolve the Claude profile".to_owned())?;
            if !profiles.adopted(account) {
                std::fs::create_dir_all(&dir)
                    .map_err(|error| format!("Could not create the profile: {error}"))?;
                env.push((
                    "CLAUDE_CONFIG_DIR".into(),
                    dir.to_string_lossy().into_owned(),
                ));
                env_remove.push("ANTHROPIC_API_KEY".into());
            }
            args.extend(["auth".into(), "login".into()]);
            if !interactive_cli {
                args.push("--claudeai".into());
            }
            "claude"
        }
        ProviderId::Devin => {
            if !profiles.adopted(account) {
                let cli = accounts::devin_cli_credentials()
                    .ok_or("Could not find the Devin CLI profile")?;
                let backup = cli.with_file_name(DEVIN_BACKUP);
                if backup.exists() {
                    return Err(format!(
                        "An earlier sign-in did not finish. Check {}",
                        backup.display()
                    ));
                }
                let owner = cli.with_file_name(DEVIN_SWAP_OWNER);
                if devin_swap_owner_alive(&owner) {
                    return Err("A Devin sign-in is already in progress".into());
                }
                create_devin_swap_owner(&owner)
                    .map_err(|error| format!("Could not mark the Devin sign-in: {error}"))?;
                let target = profiles
                    .directory(account)
                    .ok_or("Could not resolve the Devin profile")?;
                std::fs::create_dir_all(&target)
                    .map_err(|error| format!("Could not create the profile: {error}"))?;
                if cli.exists() {
                    std::fs::rename(&cli, &backup).map_err(|error| {
                        format!("Could not set your Devin login aside: {error}")
                    })?;
                }
                swap = Some(Swap {
                    cli,
                    backup,
                    owner,
                    target,
                });
            }
            args.extend([
                "auth".into(),
                "login".into(),
                "--process-model".into(),
                "in-process".into(),
            ]);
            "devin"
        }
        ProviderId::Cursor => {
            if interactive_cli {
                env.push(("NO_OPEN_BROWSER".into(), "1".into()));
            }
            args.push("login".into());
            accounts::cursor::resolve_cli_program()
        }
    };
    let display = profiles
        .account(account, None)
        .map_or_else(|| "Account".into(), |a| a.display_name());
    Ok((
        NativeLaunch {
            id: 0,
            title: format!("Sign in to {display}"),
            program: program.into(),
            args,
            env,
            env_remove,
            cwd: None,
        },
        swap,
    ))
}

fn devin_swap_owner_alive(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|owner| owner.trim().parse::<u32>().ok())
        .is_some_and(crate::orchestrator::pid_alive)
}

fn create_devin_swap_owner(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    use std::io::Write as _;
    write!(file, "{}", std::process::id())
}

fn finish_swap(swap: &Swap) -> Result<(), String> {
    let _ = std::fs::remove_file(&swap.owner);
    let moved = if swap.cli.exists() {
        std::fs::copy(&swap.cli, swap.target.join("credentials.toml"))
            .and_then(|_| std::fs::remove_file(&swap.cli))
            .map_err(|error| format!("Could not save the new login: {error}"))
    } else {
        Err("The Devin CLI did not save a login".into())
    };
    if swap.backup.exists() {
        std::fs::rename(&swap.backup, &swap.cli).map_err(|error| {
            format!(
                "Could not restore your Devin login from {}: {error}",
                swap.backup.display()
            )
        })?;
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::testing::mock_connector;
    use hl_core::apply_turn_queue_changes;

    #[test]
    fn handoff_context_is_compact_and_preserves_conversation_text() {
        let events = vec![
            AgentEvent::UserMessage("fix the distributed daemon".into()),
            AgentEvent::TextItemStarted,
            AgentEvent::TextDelta("I ".into()),
            AgentEvent::TextDelta("found the regression".into()),
            AgentEvent::ThoughtDelta("private reasoning".into()),
            AgentEvent::Compacted {
                summary: "earlier implementation decisions".into(),
                before_tokens: None,
                after_tokens: None,
            },
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        ];
        let context = compact_handoff_context(&events).unwrap();
        assert!(context.contains("User: fix the distributed daemon"));
        assert!(context.contains("Assistant: I found the regression"));
        assert!(!context.contains("private reasoning"));
        assert!(context.contains("Compacted context: earlier implementation decisions"));

        let long = vec![AgentEvent::UserMessage("é".repeat(20_000))];
        let compact = compact_handoff_context(&long).unwrap();
        assert!(compact.chars().count() <= HANDOFF_CONTEXT_CHARS + 128);
        assert!(compact.contains("omitted"));

        let prompt = prompt_with_handoff_context(&context, "continue".into());
        assert!(prompt.contains("compact transcript"));
        assert!(prompt.contains("Assistant: I found the regression"));
        assert!(prompt.ends_with("User's first prompt after handoff:\ncontinue"));
    }

    fn profiles() -> (tempfile::TempDir, Profiles) {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        (data, profiles)
    }

    fn live_in(
        connector: Connector,
        data: &Path,
    ) -> (
        Live,
        mpsc::UnboundedReceiver<EngineEvent>,
        mpsc::UnboundedReceiver<SessionNotice>,
    ) {
        let profiles = Profiles::load(data.to_owned(), false);
        let capabilities = profiles
            .accounts()
            .iter()
            .map(|record| (record.id, capabilities(record.provider)))
            .collect();
        let (events, event_rx) = mpsc::unbounded_channel();
        let (agent_notices, notice_rx) = mpsc::unbounded_channel();
        let live = Live {
            profiles,
            usage: HashMap::new(),
            capabilities,
            sessions: HashMap::new(),
            handoffs: HashMap::new(),
            configs: HashMap::new(),
            stored_configs: load_session_configs(data),
            goals: HashMap::new(),
            projects: HashMap::new(),
            owners: BTreeMap::new(),
            archived: ArchivedSessions::default(),
            archive_order_runtime: Vec::new(),
            launches: HashMap::new(),
            agents: HashMap::new(),
            active_turns: HashSet::new(),
            worktree_setups: HashMap::new(),
            pending_replacements: HashMap::new(),
            turn_queues: HashMap::new(),
            history_generation: HashMap::new(),
            cursor_warm_pending: HashMap::new(),
            cursor_warming: HashSet::new(),
            history_tail_fingerprints: HashMap::new(),
            cleared_native: HashSet::new(),
            steered: HashSet::new(),
            reverting: HashMap::new(),
            superseded: HashMap::new(),
            resume_contexts: HashMap::new(),
            pending_switch_contexts: HashMap::new(),
            data: data.to_owned(),
            agent_notices,
            connector,
            ledger: std::sync::Arc::default(),
            spend: HashMap::new(),
            search_index: history::search::SearchIndex::new(),
            tasks: JoinSet::new(),
            next_ticket: 0,
            signing_in: None,
            events,
        };
        (live, event_rx, notice_rx)
    }

    fn test_live(
        connector: Connector,
    ) -> (
        tempfile::TempDir,
        Live,
        mpsc::UnboundedReceiver<EngineEvent>,
        mpsc::UnboundedReceiver<SessionNotice>,
    ) {
        let data = tempfile::tempdir().unwrap();
        let (live, event_rx, notice_rx) = live_in(connector, data.path());
        (data, live, event_rx, notice_rx)
    }

    fn insert_test_session(live: &mut Live, id: u128) -> (SessionId, AccountId) {
        let account = AccountSlot::CodexMain.id();
        let session = SessionId::from_u128(id);
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::from_u128(id + 1000),
                    title: "draft".into(),
                    cwd: live.data.clone(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: None,
                source: None,
                fork: None,
                history_cutoff: None,
            },
        );
        (session, account)
    }

    #[test]
    fn session_config_persists_after_binding_and_restores_by_native_id() {
        let data = tempfile::tempdir().unwrap();
        let (mut live, mut events, _notices) = live_in(
            mock_connector(Vec::new(), |_, _| async move {}),
            data.path(),
        );
        let (session, account) = insert_test_session(&mut live, 910);
        for setting in [
            SessionSetting::Model("gpt-5.5".into()),
            SessionSetting::Effort("high".into()),
            SessionSetting::Mode("agent".into()),
            SessionSetting::Permission("full-access".into()),
            SessionSetting::Fast(true),
        ] {
            live.handle(EngineCommand::SetSessionConfig { session, setting });
        }
        assert!(!data.path().join(SESSION_CONFIGS_FILE).exists());

        live.handle_notice(SessionNotice::Bound {
            session,
            native_id: "native-config".into(),
        });
        assert!(data.path().join(SESSION_CONFIGS_FILE).is_file());
        while events.try_recv().is_ok() {}
        drop(live);

        let (mut restored, _events, _notices) = live_in(
            mock_connector(Vec::new(), |_, _| async move {}),
            data.path(),
        );
        let account = restored.account_ref(account).unwrap();
        let found = Found {
            account,
            native_id: "native-config".into(),
            title: "restored".into(),
            cwd: data.path().to_owned(),
            updated_at: Utc::now(),
            source: Source::Codex(PathBuf::new()),
        };
        let stable = found.session_id();
        restored.insert(found, true);

        let config = restored.configs.get(&stable).unwrap();
        assert_eq!(config.model.as_deref(), Some("gpt-5.5"));
        assert_eq!(config.effort.as_deref(), Some("high"));
        assert_eq!(config.mode.as_deref(), Some("agent"));
        assert_eq!(config.permission.as_deref(), Some("full-access"));
        assert!(config.fast);
    }

    #[test]
    fn clearing_a_session_forgets_its_stored_native_config() {
        let data = tempfile::tempdir().unwrap();
        let (mut live, _events, _notices) = live_in(
            mock_connector(Vec::new(), |_, _| async move {}),
            data.path(),
        );
        let (session, _) = insert_test_session(&mut live, 912);
        live.handle_notice(SessionNotice::Bound {
            session,
            native_id: "cleared-config".into(),
        });
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::Model("cleared-model".into()),
        });
        assert!(
            load_session_configs(data.path())
                .contains_key(&(ProviderId::Codex, "cleared-config".into()))
        );

        live.handle(EngineCommand::ClearSession { session });

        assert!(
            !load_session_configs(data.path())
                .contains_key(&(ProviderId::Codex, "cleared-config".into()))
        );
        assert_eq!(
            live.configs[&session].model.as_deref(),
            Some("cleared-model")
        );
    }

    #[test]
    fn provider_reported_config_changes_are_persisted() {
        let data = tempfile::tempdir().unwrap();
        let (mut live, _events, _notices) = live_in(
            mock_connector(Vec::new(), |_, _| async move {}),
            data.path(),
        );
        let (session, _) = insert_test_session(&mut live, 911);
        live.handle_notice(SessionNotice::Bound {
            session,
            native_id: "provider-config".into(),
        });
        live.handle_notice(SessionNotice::ModelChanged {
            session,
            model: "provider-model".into(),
        });
        live.handle_notice(SessionNotice::EffortChanged {
            session,
            effort: "medium".into(),
        });
        live.handle_notice(SessionNotice::ModeChanged {
            session,
            mode: "plan".into(),
        });

        let stored = load_session_configs(data.path());
        let config = stored
            .get(&(ProviderId::Codex, "provider-config".into()))
            .unwrap();
        assert_eq!(config.model.as_deref(), Some("provider-model"));
        assert_eq!(config.effort.as_deref(), Some("medium"));
        assert_eq!(config.mode.as_deref(), Some("plan"));
    }

    fn queue_events(
        events: &mut mpsc::UnboundedReceiver<EngineEvent>,
        current: &mut Vec<TurnQueueEntry>,
    ) -> Vec<Vec<TurnQueueEntry>> {
        let mut queues = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::TurnQueue { entries, .. } => {
                    *current = entries;
                    queues.push(current.clone());
                }
                EngineEvent::TurnQueueChanges { changes, .. } => {
                    apply_turn_queue_changes(current, &changes);
                    queues.push(current.clone());
                }
                _ => {}
            }
        }
        queues
    }

    #[test]
    fn turn_queue_reorders_and_removes_host_entries() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 80);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        for text in ["first", "second"] {
            live.handle(EngineCommand::Prompt {
                session,
                text: text.into(),
                attachments: Vec::new(),
            });
        }
        let queues = queue_events(&mut events, &mut queue_state);
        assert_eq!(queues.len(), 2);
        assert_eq!(queues[0].len(), 1);
        assert_eq!(queues[1].len(), 2);
        assert_eq!(&*queues[1][0].text, "first");
        assert_eq!(&*queues[1][1].text, "second");
        let first = queues[1][0].id;
        let second = queues[1][1].id;

        live.handle(EngineCommand::MoveQueuedPrompt {
            session,
            id: first,
            position: 1,
        });
        let queues = queue_events(&mut events, &mut queue_state);
        assert_eq!(queues.len(), 1);
        assert_eq!(&*queues[0][0].text, "second");
        assert_eq!(&*queues[0][1].text, "first");

        live.handle(EngineCommand::RemoveQueuedPrompt {
            session,
            id: second,
        });
        let queues = queue_events(&mut events, &mut queue_state);
        assert_eq!(queues.len(), 1);
        assert_eq!(queues[0].len(), 1);
        assert_eq!(queues[0][0].id, first);
    }

    #[test]
    fn due_usage_resume_queues_the_continuation_once() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 82);
        let reset = Utc::now() - chrono::Duration::seconds(1);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        live.active_turns.insert(session);

        live.fire_usage_resumes();

        assert_eq!(
            live.configs
                .get(&session)
                .and_then(|config| config.usage_resume_reset),
            None
        );
        let mut queue_state = Vec::new();
        let queues = queue_events(&mut events, &mut queue_state);
        assert!(
            queues
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off."),
            "{queues:?}"
        );

        live.fire_usage_resumes();
        let queues = queue_events(&mut events, &mut queue_state);
        assert!(queues.is_empty(), "{queues:?}");
    }

    #[test]
    fn usage_resumes_are_persisted_under_the_bound_resume_identity() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, account) = insert_test_session(&mut live, 90);
        let reset = Utc::now() + chrono::Duration::minutes(30);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        assert_eq!(load_usage_resumes(data.path()), vec![(session, reset)]);

        live.notice_bound(session, "native-usage-resume".into());

        let account = live.profiles.get(account).unwrap();
        let stable = history::session_id(&account.slug, "native-usage-resume");
        assert_ne!(stable, session);
        assert_eq!(load_usage_resumes(data.path()), vec![(stable, reset)]);

        live.sessions.clear();
        live.configs.clear();
        let (restored, _) = insert_test_session(&mut live, 91);
        live.sessions.get_mut(&restored).unwrap().native = Some("native-usage-resume".into());
        live.configs = load_usage_resumes(data.path())
            .into_iter()
            .map(|(session, reset)| {
                (
                    session,
                    SessionConfig {
                        usage_resume_reset: Some(reset),
                        ..SessionConfig::default()
                    },
                )
            })
            .collect();
        live.resolve_usage_resume_configs();
        assert_eq!(
            live.configs
                .get(&restored)
                .and_then(|config| config.usage_resume_reset),
            Some(reset)
        );
        assert!(!live.configs.contains_key(&stable));
    }

    #[test]
    fn claimed_usage_resumes_do_not_fire_in_a_second_engine() {
        let (data, mut first, mut first_events, _first_notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (_second_data, mut second, mut second_events, _second_notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        second.data = data.path().to_owned();
        let (session, _) = insert_test_session(&mut first, 92);
        insert_test_session(&mut second, 92);
        let reset = Utc::now() - chrono::Duration::seconds(1);
        first.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        second.configs.insert(
            session,
            SessionConfig {
                usage_resume_reset: Some(reset),
                ..SessionConfig::default()
            },
        );
        first.active_turns.insert(session);
        second.active_turns.insert(session);

        first.fire_usage_resumes();
        second.fire_usage_resumes();

        assert!(load_usage_resumes(data.path()).is_empty());
        let mut first_queue = Vec::new();
        assert!(
            queue_events(&mut first_events, &mut first_queue)
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off.")
        );
        let mut second_queue = Vec::new();
        assert!(
            !queue_events(&mut second_events, &mut second_queue)
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off.")
        );
        assert_eq!(
            second
                .configs
                .get(&session)
                .and_then(|config| config.usage_resume_reset),
            None,
            "the second engine reconciles its stale in-memory copy"
        );
    }

    #[test]
    fn usage_resumes_use_the_persisted_archive_state_across_engines() {
        let (data, mut first, _first_events, _first_notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (_second_data, mut second, mut second_events, _second_notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        second.data = data.path().to_owned();
        second.profiles.data = data.path().to_owned();
        let (session, _) = insert_test_session(&mut first, 94);
        insert_test_session(&mut second, 94);
        first.notice_bound(session, "native-usage-archive".into());
        second.notice_bound(session, "native-usage-archive".into());
        let reset = Utc::now() - chrono::Duration::seconds(1);
        first.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        first.set_archived(session, true);
        assert!(!second.sessions[&session].meta.archived);
        second.active_turns.insert(session);

        second.fire_usage_resumes();

        assert!(load_usage_resumes(data.path()).is_empty());
        let mut second_queue = Vec::new();
        assert!(
            !queue_events(&mut second_events, &mut second_queue)
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off."),
            "the stale in-memory archive flag must not fire the prompt"
        );
    }

    #[test]
    fn rebinding_after_a_rewind_replaces_the_previous_thread_schedule() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, account) = insert_test_session(&mut live, 95);
        live.notice_bound(session, "native-before-rewind".into());
        let reset = Utc::now() + chrono::Duration::minutes(30);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        let account = live.profiles.get(account).unwrap();
        let old = history::session_id(&account.slug, "native-before-rewind");
        let new = history::session_id(&account.slug, "native-after-rewind");
        assert_eq!(load_usage_resumes(data.path()), vec![(old, reset)]);

        live.reverting.insert(
            session,
            PendingRevert {
                thread_id: "native-before-rewind".into(),
                turn: 0,
            },
        );
        live.sessions.get_mut(&session).unwrap().native = None;
        live.notice_bound(session, "native-after-rewind".into());

        assert_eq!(load_usage_resumes(data.path()), vec![(new, reset)]);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(None),
        });
        assert!(load_usage_resumes(data.path()).is_empty());
    }

    #[test]
    fn unreadable_archive_state_leaves_usage_resumes_scheduled() {
        let (data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 96);
        live.notice_bound(session, "native-unreadable-archive".into());
        let reset = Utc::now() - chrono::Duration::seconds(1);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        live.active_turns.insert(session);
        let archive = data.path().join(ARCHIVED_FILE);
        std::fs::write(&archive, "[\"other\"").unwrap();

        live.fire_usage_resumes();

        let stable = live.usage_resume_storage_id(session);
        assert_eq!(load_usage_resumes(data.path()), vec![(stable, reset)]);
        let mut queue_state = Vec::new();
        assert!(
            !queue_events(&mut events, &mut queue_state)
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off.")
        );

        std::fs::remove_file(&archive).unwrap();
        live.fire_usage_resumes();
        assert!(load_usage_resumes(data.path()).is_empty());
        assert!(
            queue_events(&mut events, &mut queue_state)
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off.")
        );
    }

    #[cfg(unix)]
    #[test]
    fn usage_resume_write_failure_keeps_the_due_schedule() {
        use std::os::unix::fs::PermissionsExt as _;

        let (data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 97);
        let reset = Utc::now() - chrono::Duration::seconds(1);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        live.active_turns.insert(session);
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(data.path().join(".usage-resume.lock"))
            .unwrap();
        let resume_path = data.path().join(USAGE_RESUME_FILE);
        std::fs::set_permissions(&resume_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

        live.fire_usage_resumes();

        std::fs::set_permissions(data.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let stable = live.usage_resume_storage_id(session);
        assert_eq!(load_usage_resumes(data.path()), vec![(stable, reset)]);
        assert_eq!(
            live.configs
                .get(&session)
                .and_then(|config| config.usage_resume_reset),
            Some(reset)
        );
        let mut queue_state = Vec::new();
        assert!(
            !queue_events(&mut events, &mut queue_state)
                .iter()
                .flatten()
                .any(|entry| entry.text.as_ref() == "Continue where you left off.")
        );
    }

    #[test]
    fn unresolvable_usage_resumes_are_not_consumed() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let unknown = SessionId::from_u128(93);
        let reset = Utc::now() - chrono::Duration::seconds(1);
        write_usage_resumes(data.path(), vec![(unknown, reset)]).unwrap();

        live.fire_usage_resumes();

        assert_eq!(load_usage_resumes(data.path()), vec![(unknown, reset)]);
    }

    #[tokio::test]
    async fn compact_and_review_commands_cancel_usage_resumes() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 98);
        for command in [
            EngineCommand::CompactSession {
                session,
                instructions: None,
            },
            EngineCommand::StartReview {
                session,
                target: ReviewTarget::Uncommitted,
            },
        ] {
            let reset = Utc::now() + chrono::Duration::minutes(30);
            live.handle(EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::UsageResume(Some(reset)),
            });
            live.handle(command);
            assert_eq!(
                live.configs
                    .get(&session)
                    .and_then(|config| config.usage_resume_reset),
                None
            );
            assert!(load_usage_resumes(data.path()).is_empty());
        }
    }

    #[tokio::test]
    async fn manual_prompts_cancel_usage_resume_and_persistence_follows_the_setting() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 83);
        let reset = Utc::now() + chrono::Duration::minutes(30);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        assert_eq!(
            load_usage_resumes(data.path()),
            vec![(session, reset)],
            "scheduled reset should be durable"
        );

        live.handle(EngineCommand::Prompt {
            session,
            text: "retry now".into(),
            attachments: Vec::new(),
        });

        assert_eq!(
            live.configs
                .get(&session)
                .and_then(|config| config.usage_resume_reset),
            None
        );
        assert!(load_usage_resumes(data.path()).is_empty());
    }

    #[tokio::test]
    async fn lifecycle_actions_clear_usage_resume_schedules() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (cancelled, _) = insert_test_session(&mut live, 84);
        let (cleared, _) = insert_test_session(&mut live, 85);
        let (forked_parent, _) = insert_test_session(&mut live, 86);
        let reset = Utc::now() + chrono::Duration::minutes(30);
        for session in [cancelled, cleared, forked_parent] {
            live.handle(EngineCommand::SetSessionConfig {
                session,
                setting: SessionSetting::UsageResume(Some(reset)),
            });
        }

        live.handle(EngineCommand::CancelTurn { session: cancelled });
        live.handle(EngineCommand::ClearSession { session: cleared });
        live.fork_session(forked_parent, None, "fork");

        assert_eq!(
            live.configs
                .get(&cancelled)
                .and_then(|config| config.usage_resume_reset),
            None
        );
        assert_eq!(
            live.configs
                .get(&cleared)
                .and_then(|config| config.usage_resume_reset),
            None
        );
        assert_eq!(
            live.configs
                .get(&forked_parent)
                .and_then(|config| config.usage_resume_reset),
            Some(reset),
            "forking does not cancel the parent's own schedule"
        );
        let fork = live
            .sessions
            .values()
            .find(|entry| entry.meta.parent == Some(forked_parent))
            .map(|entry| entry.meta.id)
            .expect("the fork is created");
        assert!(
            live.configs
                .get(&fork)
                .and_then(|config| config.usage_resume_reset)
                .is_none(),
            "forks do not inherit a pending usage resume"
        );
        assert_eq!(
            load_usage_resumes(data.path()),
            vec![(forked_parent, reset)]
        );
    }

    #[test]
    fn removing_a_project_prunes_usage_resume_schedules() {
        let (data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 87);
        let project = live.sessions[&session].meta.project;
        let reset = Utc::now() + chrono::Duration::minutes(30);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });

        live.handle(EngineCommand::RemoveProject { project });

        assert!(!live.configs.contains_key(&session));
        assert!(load_usage_resumes(data.path()).is_empty());
    }

    #[tokio::test]
    async fn finishing_a_turn_starts_the_next_shared_prompt_with_user_echo() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, account) = insert_test_session(&mut live, 81);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        live.handle(EngineCommand::Prompt {
            session,
            text: "queued follow-up".into(),
            attachments: Vec::new(),
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle_notice(SessionNotice::TurnFinished { session, account });

        let mut saw_echo = false;
        let mut saw_empty_queue = false;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::Agent {
                    event: AgentEvent::UserMessage(text),
                    ..
                } if text == "queued follow-up" => saw_echo = true,
                EngineEvent::TurnQueue { entries, .. } if entries.is_empty() => {
                    saw_empty_queue = true;
                }
                EngineEvent::TurnQueueChanges { changes, .. }
                    if changes
                        .iter()
                        .any(|change| matches!(change, TurnQueueChange::Removed { .. })) =>
                {
                    saw_empty_queue = true;
                }
                _ => {}
            }
        }
        assert!(saw_empty_queue);
        assert!(saw_echo);
        assert!(live.active_turns.contains(&session));
    }

    #[tokio::test]
    async fn a_handoff_prompt_echoes_the_users_text_without_hidden_context() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 88);
        live.handoffs.insert(
            session,
            HandoffState {
                id: "handoff".into(),
                transcript: live.data.join("transcript.jsonl"),
                context: Some("prior conversation context".into()),
            },
        );

        live.handle(EngineCommand::Prompt {
            session,
            text: "continue the migration".into(),
            attachments: Vec::new(),
        });

        let mut saw_plain_echo = false;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::Agent {
                event: AgentEvent::UserMessage(text),
                ..
            } = event
            {
                saw_plain_echo |= text == "continue the migration";
                assert!(!text.contains("prior conversation context"));
            }
        }
        assert!(saw_plain_echo);
    }

    #[tokio::test]
    async fn a_queue_prompt_that_arrives_after_the_turn_ended_acknowledges_an_empty_queue() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 84);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id: TurnQueueId::from_u128(8401),
            text: "too late to queue".into(),
            attachments: Vec::new(),
        });
        let mut saw_settled = false;
        let mut saw_full_queue = false;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::TurnQueueChanges { changes, .. } => {
                    saw_settled |= changes.iter().any(|change| {
                        matches!(
                            change,
                            TurnQueueChange::Settled { id } if *id == TurnQueueId::from_u128(8401)
                        )
                    });
                }
                EngineEvent::TurnQueue { .. } => saw_full_queue = true,
                _ => {}
            }
        }
        assert!(saw_settled);
        assert!(!saw_full_queue);
    }

    #[test]
    fn duplicate_queue_ids_are_idempotent() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 85);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let id = TurnQueueId::from_u128(8501);
        for _ in 0..2 {
            live.handle(EngineCommand::QueuePrompt {
                session,
                id,
                text: "same retried command".into(),
                attachments: Vec::new(),
            });
        }
        let queues = queue_events(&mut events, &mut queue_state);
        assert_eq!(queues.len(), 2);
        assert!(queues.iter().all(|entries| entries.len() == 1));
    }

    #[test]
    fn editing_a_shared_prompt_updates_text_in_place_and_preserves_attachments() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 84);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let id = TurnQueueId::from_u128(8401);
        let behind = TurnQueueId::from_u128(8402);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id,
            text: "before edit".into(),
            attachments: vec![hl_core::Attachment::Image {
                mime: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }],
        });
        live.handle(EngineCommand::QueuePrompt {
            session,
            id: behind,
            text: "still behind".into(),
            attachments: Vec::new(),
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::EditQueuedPrompt {
            session,
            id,
            text: "after edit".into(),
            attachments: None,
        });

        let queues = queue_events(&mut events, &mut queue_state);
        let entries = queues.last().expect("edit emits a queue update");
        assert_eq!(
            entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![id, behind],
            "in-place edits preserve queue order"
        );
        assert_eq!(&*entries[0].text, "after edit");
        assert_eq!(entries[0].attachment_count, 1);
        let work = live
            .turn_queues
            .get(&session)
            .and_then(|queue| queue.front())
            .expect("edited prompt remains queued");
        let SessionControl::Prompt { text, attachments } = &work.control else {
            panic!("edited work must remain a prompt");
        };
        assert_eq!(text, "after edit");
        assert_eq!(attachments.len(), 1);

        live.handle(EngineCommand::EditQueuedPrompt {
            session,
            id,
            text: "attachments replaced".into(),
            attachments: Some(Vec::new()),
        });
        let queues = queue_events(&mut events, &mut queue_state);
        let entries = queues.last().expect("attachment edit emits a queue update");
        assert_eq!(entries[0].attachment_count, 0);
        let work = live
            .turn_queues
            .get(&session)
            .and_then(|queue| queue.front())
            .expect("edited prompt remains queued");
        let SessionControl::Prompt { text, attachments } = &work.control else {
            panic!("edited work must remain a prompt");
        };
        assert_eq!(text, "attachments replaced");
        assert!(attachments.is_empty());
    }

    #[test]
    fn splicing_shared_prompt_attachments_preserves_untouched_attachments() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 90);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let id = TurnQueueId::from_u128(9001);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id,
            text: "attached follow-up".into(),
            attachments: vec![hl_core::Attachment::Image {
                mime: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }],
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::SpliceQueuedPromptAttachments {
            session,
            id,
            text: Some("attached follow-up edited".into()),
            start: 1,
            remove: 0,
            insert: vec![hl_core::Attachment::File(PathBuf::from("notes.txt"))],
        });

        let queues = queue_events(&mut events, &mut queue_state);
        let entries = queues.last().expect("splice emits a queue update");
        assert_eq!(&*entries[0].text, "attached follow-up edited");
        assert_eq!(entries[0].attachment_count, 2);
        assert_eq!(entries[0].attachment_revision, 1);
        let work = live
            .turn_queues
            .get(&session)
            .and_then(|queue| queue.front())
            .expect("spliced prompt remains queued");
        let SessionControl::Prompt {
            text, attachments, ..
        } = &work.control
        else {
            panic!("spliced work must remain a prompt");
        };
        assert_eq!(text, "attached follow-up edited");
        assert_eq!(attachments.len(), 2);
        assert!(matches!(attachments[0], hl_core::Attachment::Image { .. }));
        assert!(matches!(
            attachments[1],
            hl_core::Attachment::File(ref path) if path == &PathBuf::from("notes.txt")
        ));

        live.handle(EngineCommand::SpliceQueuedPromptAttachments {
            session,
            id,
            text: None,
            start: 1,
            remove: 1,
            insert: Vec::new(),
        });
        let queues = queue_events(&mut events, &mut queue_state);
        let entries = queues.last().expect("removal emits a queue update");
        assert_eq!(entries[0].attachment_count, 1);
        assert_eq!(entries[0].attachment_revision, 2);
        let work = live
            .turn_queues
            .get(&session)
            .and_then(|queue| queue.front())
            .expect("spliced prompt remains queued");
        let SessionControl::Prompt { attachments, .. } = &work.control else {
            panic!("spliced work must remain a prompt");
        };
        assert_eq!(attachments.len(), 1);
        assert!(matches!(attachments[0], hl_core::Attachment::Image { .. }));

        live.handle(EngineCommand::SpliceQueuedPromptAttachments {
            session,
            id,
            text: None,
            start: 1,
            remove: 0,
            insert: Vec::new(),
        });
        assert!(
            queue_events(&mut events, &mut queue_state).is_empty(),
            "empty splices should not broadcast redundant queue state"
        );

        live.handle(EngineCommand::SpliceQueuedPromptAttachments {
            session,
            id,
            text: None,
            start: 2,
            remove: 1,
            insert: Vec::new(),
        });
        let queues = queue_events(&mut events, &mut queue_state);
        assert_eq!(
            queues.len(),
            1,
            "invalid splices restore the authoritative queue"
        );
        assert_eq!(queues[0][0].attachment_count, 1);
        assert_eq!(queues[0][0].attachment_revision, 2);
        let work = live
            .turn_queues
            .get(&session)
            .and_then(|queue| queue.front())
            .expect("invalid splices leave the prompt queued");
        let SessionControl::Prompt { attachments, .. } = &work.control else {
            panic!("spliced work must remain a prompt");
        };
        assert_eq!(attachments.len(), 1);
    }

    #[test]
    fn editing_a_shared_prompt_without_changes_does_not_broadcast() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 89);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let id = TurnQueueId::from_u128(8901);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id,
            text: "already current".into(),
            attachments: Vec::new(),
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::EditQueuedPrompt {
            session,
            id,
            text: "already current".into(),
            attachments: None,
        });

        assert!(
            queue_events(&mut events, &mut queue_state).is_empty(),
            "unchanged edits should not broadcast redundant queue state"
        );
    }

    #[test]
    fn editing_a_shared_prompt_rejects_empty_text_without_mutating_the_queue() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 88);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let id = TurnQueueId::from_u128(8801);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id,
            text: "keep me".into(),
            attachments: Vec::new(),
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::EditQueuedPrompt {
            session,
            id,
            text: "   ".into(),
            attachments: None,
        });

        let queues = queue_events(&mut events, &mut queue_state);
        let entries = queues.last().expect("rejected edits refresh the queue");
        assert_eq!(entries.len(), 1);
        assert_eq!(&*entries[0].text, "keep me");
    }

    #[test]
    fn a_failed_atomic_steer_requeues_the_original_prompt_control() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 87);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let id = TurnQueueId::from_u128(8701);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id,
            text: "preserve me".into(),
            attachments: vec![hl_core::Attachment::Image {
                mime: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }],
        });
        live.handle(EngineCommand::QueuePrompt {
            session,
            id: TurnQueueId::from_u128(8702),
            text: "remain behind me".into(),
            attachments: Vec::new(),
        });
        live.sessions.remove(&session);
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::SteerQueuedPrompt { session, id });

        let queues = queue_events(&mut events, &mut queue_state);
        let entries = queues.last().expect("failed steer emits queue state");
        assert_eq!(
            entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![id, TurnQueueId::from_u128(8702)],
            "failed dispatches must restore the original front position"
        );
        let work = live
            .turn_queues
            .get(&session)
            .and_then(|queue| queue.front())
            .expect("failed steer is requeued");
        assert_eq!(work.id, id);
        assert!(
            matches!(work.control, SessionControl::Prompt { .. }),
            "failed steer must not remain a steer control"
        );
    }

    #[test]
    fn disconnecting_reports_shared_queue_entries_for_restoration() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 86);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id: TurnQueueId::from_u128(8601),
            text: "restore after disconnect".into(),
            attachments: Vec::new(),
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle_notice(SessionNotice::Disconnected { session });

        let mut cancelled = None;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::TurnQueueCancelled { entries, .. } = event {
                cancelled = Some(entries);
            }
        }
        assert_eq!(
            &*cancelled.expect("disconnect reports queued entries")[0].text,
            "restore after disconnect"
        );
        assert!(!live.turn_queues.contains_key(&session));
    }

    #[test]
    fn cancelling_a_turn_reports_the_shared_queue_entries() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 82);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let ids = [TurnQueueId::from_u128(8201), TurnQueueId::from_u128(8202)];
        for (id, text) in ids.iter().zip(["first", "second"]) {
            live.handle(EngineCommand::QueuePrompt {
                session,
                id: *id,
                text: text.into(),
                attachments: Vec::new(),
            });
        }
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::CancelTurn { session });

        let mut cancelled = None;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::TurnQueueCancelled { entries, .. } = event {
                cancelled = Some(entries);
            }
        }
        let cancelled = cancelled.expect("cancel reports queued entries");
        assert_eq!(cancelled.len(), 2);
        assert_eq!(cancelled[0].id, ids[0]);
        assert_eq!(cancelled[1].id, ids[1]);
        assert!(!live.turn_queues.contains_key(&session));
    }

    #[tokio::test]
    async fn steering_the_front_shared_prompt_is_atomic_and_preserves_attachments() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 83);
        let mut queue_state = Vec::new();
        live.active_turns.insert(session);
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
        live.agents.insert(session, control_tx);
        let id = TurnQueueId::from_u128(8301);
        live.handle(EngineCommand::QueuePrompt {
            session,
            id,
            text: "steer me".into(),
            attachments: vec![hl_core::Attachment::Image {
                mime: "image/png".into(),
                data: vec![1, 2, 3].into(),
            }],
        });
        let _ = queue_events(&mut events, &mut queue_state);

        live.handle(EngineCommand::SteerQueuedPrompt { session, id });

        let Some(SessionControl::Steer { text, attachments }) = control_rx.recv().await else {
            panic!("front queued prompt did not become one steer control");
        };
        assert_eq!(text, "steer me");
        assert_eq!(attachments.len(), 1);
        let queues = queue_events(&mut events, &mut queue_state);
        assert_eq!(queues.len(), 1);
        assert!(queues[0].is_empty());
        assert!(!live.turn_queues.contains_key(&session));
    }

    #[tokio::test]
    async fn replacing_a_session_preserves_and_rebroadcasts_its_shared_queue() {
        let (data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 85);
        let reset = Utc::now() + chrono::Duration::minutes(30);
        live.handle(EngineCommand::SetSessionConfig {
            session,
            setting: SessionSetting::UsageResume(Some(reset)),
        });
        let queued_id = TurnQueueId::from_u128(8501);
        live.turn_queues.insert(
            session,
            VecDeque::from([QueuedWork {
                id: queued_id,
                control: SessionControl::Prompt {
                    text: "queued across replacement".into(),
                    attachments: Vec::new(),
                },
                attachment_revision: 0,
            }]),
        );
        live.handoffs.insert(
            session,
            HandoffState {
                id: "replacement-handoff".into(),
                transcript: live.data.join("replacement-transcript.jsonl"),
                context: None,
            },
        );
        live.history_generation.insert(session, 7);
        let entry = live.sessions.get(&session).unwrap();
        let account = live.account_ref(entry.account).unwrap();
        let cwd = entry.meta.cwd.clone();
        let found = crate::history::Found {
            account,
            native_id: "replacement-native".into(),
            title: "replacement".into(),
            cwd,
            updated_at: Utc::now(),
            source: crate::history::Source::Codex(PathBuf::new()),
        };
        let replacement = found.session_id();

        live.resolve(&mut vec![found], session, Utc::now());

        assert!(!live.turn_queues.contains_key(&session));
        assert_eq!(live.turn_queues[&replacement].len(), 1);
        assert!(!live.configs.contains_key(&session));
        assert_eq!(
            live.configs
                .get(&replacement)
                .and_then(|config| config.usage_resume_reset),
            None,
            "replacement clears the pending usage resume"
        );
        assert!(load_usage_resumes(data.path()).is_empty());
        assert!(!live.handoffs.contains_key(&session));
        assert_eq!(
            live.handoffs[&replacement].id.as_str(),
            "replacement-handoff"
        );
        assert!(!live.history_generation.contains_key(&session));
        assert_eq!(live.history_generation[&replacement], 8);
        let mut saw_replacement = false;
        let mut saw_bound = false;
        let mut saw_cleared_config = false;
        let mut rebroadcast = None;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::SessionReplaced { old, new } => {
                    saw_replacement = old == session && new.id == replacement;
                }
                EngineEvent::SessionBound {
                    session: bound_session,
                    native_id,
                    resume_session,
                } if bound_session == replacement => {
                    saw_bound = native_id == "replacement-native" && resume_session == replacement;
                }
                EngineEvent::SessionConfig {
                    session: configured_session,
                    config,
                } if configured_session == replacement => {
                    saw_cleared_config = config.usage_resume_reset.is_none();
                }
                EngineEvent::TurnQueue {
                    session: queued_session,
                    entries,
                } if queued_session == replacement => {
                    rebroadcast = Some(entries);
                }
                _ => {}
            }
        }
        assert!(saw_replacement);
        assert!(saw_bound);
        assert!(saw_cleared_config);
        let entries = rebroadcast.expect("migrated queues are rebroadcast for replay clients");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, queued_id);
    }

    #[tokio::test]
    async fn replacing_an_active_session_is_deferred_until_the_turn_finishes() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, account_id) = insert_test_session(&mut live, 86);
        live.active_turns.insert(session);
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
        live.agents.insert(session, control_tx);
        live.handle(EngineCommand::Prompt {
            session,
            text: "queued before replacement".into(),
            attachments: Vec::new(),
        });
        let _ = events.try_recv();
        let entry = live.sessions.get(&session).unwrap();
        let account = live.account_ref(entry.account).unwrap();
        let cwd = entry.meta.cwd.clone();
        let found = crate::history::Found {
            account,
            native_id: "active-replacement-native".into(),
            title: "active replacement".into(),
            cwd,
            updated_at: Utc::now(),
            source: crate::history::Source::Codex(PathBuf::new()),
        };
        let replacement = found.session_id();
        let mut found = vec![found];

        live.resolve(&mut found, session, Utc::now());

        assert!(found.is_empty());
        assert!(live.sessions.contains_key(&session));
        assert!(!live.sessions.contains_key(&replacement));
        assert!(
            events.try_recv().is_err(),
            "active replacement should not emit yet"
        );

        live.handle_notice(SessionNotice::TurnFinished {
            session,
            account: account_id,
        });

        assert!(found.is_empty());
        assert!(!live.sessions.contains_key(&session));
        assert!(live.sessions.contains_key(&replacement));
        assert!(live.active_turns.contains(&replacement));
        assert!(!live.turn_queues.contains_key(&replacement));
        assert!(matches!(control_rx.try_recv(), Ok(SessionControl::Close)));
        let mut saw_echo = false;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::Agent {
                session: echoed_session,
                event: AgentEvent::UserMessage(text),
            } = event
                && echoed_session == replacement
                && text == "queued before replacement"
            {
                saw_echo = true;
            }
        }
        assert!(saw_echo);
    }

    #[tokio::test]
    async fn steering_a_non_front_shared_prompt_replays_the_authoritative_queue() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 84);
        live.active_turns.insert(session);
        let (control_tx, mut control_rx) = mpsc::unbounded_channel();
        live.agents.insert(session, control_tx);
        let first = TurnQueueId::from_u128(8401);
        let second = TurnQueueId::from_u128(8402);
        for (id, text) in [(first, "first"), (second, "second")] {
            live.handle(EngineCommand::QueuePrompt {
                session,
                id,
                text: text.into(),
                attachments: Vec::new(),
            });
        }
        while events.try_recv().is_ok() {}

        live.handle(EngineCommand::SteerQueuedPrompt {
            session,
            id: second,
        });

        assert!(control_rx.try_recv().is_err());
        let mut full = None;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::TurnQueue { entries, .. } => full = Some(entries),
                EngineEvent::TurnQueueChanges { .. } => {
                    panic!("failed queued steering must not emit incremental changes")
                }
                _ => {}
            }
        }
        let entries = full.expect("failed queued steering replays the full queue");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, first);
        assert_eq!(entries[1].id, second);
        assert_eq!(live.turn_queues[&session].len(), 2);
    }

    #[test]
    fn handoff_inbox_imports_a_received_worktree_session() {
        let (_data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let root = tempfile::tempdir().unwrap();
        let worktree = root.path().join("worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let transcript = root.path().join("transcript.jsonl");
        std::fs::write(
            &transcript,
            "{\"role\":\"user\",\"text\":\"continue this\"}\n",
        )
        .unwrap();
        crate::handoff::write_inbox_record(
            &live.data.join("handoffs/inbox"),
            &crate::handoff::HandoffInboxRecord {
                version: 1,
                id: "incoming-1".into(),
                title: "Migrated chat".into(),
                provider: Some("claude".into()),
                native_id: Some("native-1".into()),
                worktree: worktree.clone(),
                transcript: transcript.clone(),
                received_at: Utc::now(),
                archived: false,
                deleted: false,
            },
        )
        .unwrap();

        live.import_handoff_inbox();

        let session = crate::handoff::session_id_for_handoff("incoming-1");
        let entry = live.sessions.get(&session).unwrap();
        assert_eq!(entry.meta.title, "Migrated chat");
        assert_eq!(entry.meta.cwd, worktree);
        assert_eq!(entry.account, AccountSlot::ClaudeMain.id());
        assert_eq!(entry.native.as_deref(), Some("native-1"));
        assert_eq!(live.handoffs[&session].transcript, transcript);
        assert!(
            live.handoffs[&session]
                .context
                .as_deref()
                .is_some_and(|context| context.contains("continue this"))
        );
    }

    #[test]
    fn scratch_descendants_share_the_scratch_project() {
        let (_data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let scratch = live.profiles.data.join("scratch");
        let first = scratch.join("20261209-080000-aaaaaaaa");
        let second = scratch.join("20261209-080001-bbbbbbbb");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();

        let first_project = live.project_for(&first);
        let second_project = live.project_for(&second);

        assert_eq!(first_project, second_project);
        assert_eq!(live.projects.len(), 1);
        assert_eq!(live.projects[&first_project].root, scratch);
    }

    #[test]
    fn scoped_stores_keep_shared_profile_logs_with_their_first_owner() {
        let (_data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let shared = tempfile::tempdir().unwrap();
        live.profiles
            .set_home(AccountSlot::CodexMain.id(), shared.path().to_owned())
            .unwrap();
        live.profiles
            .set_home(AccountSlot::CodexAlt.id(), shared.path().to_owned())
            .unwrap();
        assert_eq!(
            live.stores(Some(AccountSlot::CodexMain.id())).codex.len(),
            1
        );
        assert!(
            live.stores(Some(AccountSlot::CodexAlt.id()))
                .codex
                .is_empty()
        );
        assert_eq!(live.stores(None).codex.len(), 1);
    }

    #[test]
    fn stale_history_jobs_are_discarded() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let session = SessionId::from_u128(1);
        live.history_generation.insert(session, 2);
        live.complete(Job::History(
            session,
            1,
            Ok(history::HistoryPage {
                base_seq: 0,
                events: vec![AgentEvent::UserMessage("stale".into())],
                next_seq: 1,
                cursor_hash: 1,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
            false,
        ));
        assert!(events.try_recv().is_err());

        live.complete(Job::History(
            session,
            2,
            Ok(history::HistoryPage {
                base_seq: 0,
                events: vec![AgentEvent::UserMessage("fresh".into())],
                next_seq: 1,
                cursor_hash: 1,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
            false,
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::History { session: got, events: items, .. })
                if got == session && items == vec![AgentEvent::UserMessage("fresh".into())]
        ));
    }

    #[test]
    fn cursor_history_jobs_do_not_cancel_each_other() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let session = SessionId::from_u128(1);
        live.history_generation.insert(session, 1);
        for text in ["first chunk", "second chunk"] {
            live.complete(Job::History(
                session,
                1,
                Ok(history::HistoryPage {
                    base_seq: 0,
                    events: vec![AgentEvent::UserMessage(text.into())],
                    next_seq: 1,
                    cursor_hash: 1,
                    reset: false,
                    speculative_tail: false,
                    has_more: false,
                }),
                false,
            ));
        }
        for expected in ["first chunk", "second chunk"] {
            assert!(matches!(
                events.try_recv(),
                Ok(EngineEvent::History { events, .. })
                    if events == vec![AgentEvent::UserMessage(expected.into())]
            ));
        }
    }

    #[test]
    fn failed_history_jobs_emit_a_terminal_history_error() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let session = SessionId::from_u128(1);
        live.history_generation.insert(session, 1);
        live.complete(Job::History(session, 1, Err("read failed".into()), false));
        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::HistoryError { session: got, error })
                if got == session && error == "read failed"
        ));
    }

    #[test]
    fn reset_history_from_the_beginning_is_complete_when_it_has_a_cursor() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let session = SessionId::from_u128(1);
        live.history_generation.insert(session, 1);
        live.complete(Job::History(
            session,
            1,
            Ok(history::HistoryPage {
                base_seq: 0,
                events: vec![AgentEvent::UserMessage("whole".into())],
                next_seq: 1,
                cursor_hash: 11,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
            false,
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::History {
                complete: true,
                reset: true,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn partial_forward_history_from_the_beginning_is_not_complete() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let session = SessionId::from_u128(1);
        live.history_generation.insert(session, 1);
        live.complete(Job::History(
            session,
            1,
            Ok(history::HistoryPage {
                base_seq: 0,
                events: vec![AgentEvent::UserMessage("first".into())],
                next_seq: 1,
                cursor_hash: 11,
                reset: false,
                speculative_tail: false,
                has_more: true,
            }),
            false,
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::History {
                complete: false,
                has_more: true,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn cursor_warming_starts_when_a_new_session_source_is_discovered() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"question"}]}}"#,
                "\n",
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}}"#,
                "\n"
            ),
        )
        .unwrap();
        let account = AccountSlot::CodexMain.id();
        let session = SessionId::random();
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "draft".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: Some("native-new".into()),
                source: None,
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::LoadHistory { session });
        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::History {
                events,
                cursor_hash: 0,
                ..
            }) if events.is_empty()
        ));
        assert!(live.cursor_warm_pending.contains_key(&session));

        live.upsert(history::Found {
            account: live.account_ref(account).unwrap(),
            native_id: "native-new".into(),
            title: "discovered".into(),
            cwd: dir.path().to_owned(),
            updated_at: Utc::now(),
            source: Source::Codex(transcript),
        });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }

        loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    session: got,
                    events: items,
                    cursor_hash,
                    reset: true,
                    ..
                }) => {
                    assert_eq!(got, session);
                    assert_ne!(cursor_hash, 0);
                    assert!(items.iter().any(|event| matches!(
                        event,
                        AgentEvent::UserMessage(text) if text == "question"
                    )));
                    break;
                }
                Ok(_) => continue,
                Err(error) => panic!("missing warmed cursor history: {error}"),
            }
        }
        assert!(!live.cursor_warm_pending.contains_key(&session));
    }

    #[tokio::test]
    async fn unchanged_cursor_warm_only_sends_history_metadata() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"question"}]}}
"#,
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}}
"#
            ),
        )
        .unwrap();
        let session = SessionId::random();
        let account = AccountSlot::CodexMain.id();
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "sync".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: None,
                source: Some(Source::Codex(transcript)),
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::LoadHistory { session });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }

        let mut histories = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::History {
                events: items,
                cursor_hash,
                reset,
                ..
            } = event
            {
                histories.push((items, cursor_hash, reset));
            }
        }
        assert_eq!(histories.len(), 2);
        assert!(!histories[0].0.is_empty());
        assert_eq!(histories[0].1, 0);
        assert!(histories[0].2);
        assert!(histories[1].0.is_empty());
        assert_ne!(histories[1].1, 0);
        assert!(!histories[1].2);
    }

    #[tokio::test]
    async fn small_journal_catchup_returns_a_cursor_on_initial_load() {
        let (data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let turn = |index: usize| {
            format!(
                concat!(
                    "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {index}\"}}]}}}}\n",
                    "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {index}\"}}]}}}}\n"
                ),
                index = index
            )
        };
        std::fs::write(&transcript, turn(0)).unwrap();
        let source = Source::Codex(transcript.clone());
        history::ensure_history_tail_page(&source, &data.path().join("history-events"), true)
            .unwrap()
            .unwrap();
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        write!(file, "{}", turn(1)).unwrap();
        drop(file);

        let session = SessionId::random();
        let account = AccountSlot::CodexMain.id();
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "sync".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: None,
                source: Some(source),
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::LoadHistory { session });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    events: items,
                    cursor_hash,
                    ..
                }) => {
                    assert_ne!(cursor_hash, 0);
                    assert!(items.iter().any(
                        |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 1")
                    ));
                    break;
                }
                Ok(_) => continue,
                Err(error) => panic!("missing cached initial history: {error}"),
            }
        }
        assert!(!live.cursor_warm_pending.contains_key(&session));
    }

    #[tokio::test]
    async fn sync_from_keeps_a_full_chunk_delta_with_an_open_turn_aligned() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let turn = |index: usize| {
            format!(
                concat!(
                    "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {index}\"}}]}}}}\n",
                    "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {index}\"}}]}}}}\n"
                ),
                index = index
            )
        };
        std::fs::write(&transcript, turn(0)).unwrap();
        let session = SessionId::random();
        let account = AccountSlot::CodexMain.id();
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "sync".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: None,
                source: Some(Source::Codex(transcript.clone())),
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::LoadHistory { session });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let mut initial_seen = false;
        let first = loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    next_seq,
                    cursor_hash,
                    ..
                }) if initial_seen && cursor_hash != 0 => break (next_seq, cursor_hash),
                Ok(EngineEvent::History { .. }) => initial_seen = true,
                Ok(_) => continue,
                Err(error) => panic!("missing initial history: {error}"),
            }
        };

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        for index in 1..=150 {
            write!(file, "{}", turn(index)).unwrap();
        }
        drop(file);
        live.handle(EngineCommand::SyncFrom {
            session,
            after: HistoryCursor {
                seq: first.0,
                hash: first.1,
            },
            limit: 300,
            tool_content: true,
            complete: false,
        });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let page = loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    base_seq, reset, ..
                }) => break (base_seq, reset),
                Ok(_) => continue,
                Err(error) => panic!("missing history delta: {error}"),
            }
        };
        assert!(!page.1);
        assert_eq!(page.0, first.0);
    }

    #[tokio::test]
    async fn sync_from_returns_only_appended_history_events() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("chat.jsonl");
        let turn = |index: usize| {
            format!(
                concat!(
                    "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"question {index}\"}}]}}}}\n",
                    "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"answer {index}\"}}]}}}}\n"
                ),
                index = index
            )
        };
        std::fs::write(&transcript, turn(0)).unwrap();
        let session = SessionId::random();
        let account = AccountSlot::CodexMain.id();
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "sync".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: None,
                source: Some(Source::Codex(transcript.clone())),
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::LoadHistory { session });
        let base_generation = live.history_generation[&session];
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let mut initial_seen = false;
        let first = loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    events: items,
                    next_seq,
                    cursor_hash,
                    reset,
                    ..
                }) if initial_seen && cursor_hash != 0 => {
                    break (items, next_seq, cursor_hash, reset);
                }
                Ok(EngineEvent::History {
                    events: items,
                    cursor_hash,
                    reset,
                    ..
                }) => {
                    assert!(!initial_seen);
                    assert!(reset);
                    assert_eq!(cursor_hash, 0);
                    assert!(items.iter().any(
                        |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 0")
                    ));
                    initial_seen = true;
                }
                Ok(_) => continue,
                Err(error) => panic!("missing initial history: {error}"),
            }
        };
        assert_ne!(first.2, 0);

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap();
        write!(file, "{}", turn(1)).unwrap();
        drop(file);
        live.handle(EngineCommand::SyncFrom {
            session,
            after: HistoryCursor {
                seq: first.1,
                hash: first.2,
            },
            limit: 0,
            tool_content: true,
            complete: false,
        });
        assert_eq!(live.history_generation[&session], base_generation);
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let second = loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    events: items,
                    base_seq,
                    next_seq,
                    cursor_hash,
                    reset,
                    ..
                }) => break (items, base_seq, next_seq, cursor_hash, reset),
                Ok(_) => continue,
                Err(error) => panic!("missing history delta: {error}"),
            }
        };
        assert!(!second.4);
        assert_eq!(second.1, first.1);
        assert!(second.2 > first.1);
        assert!(
            second.0.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 1")
            )
        );
        assert!(
            !second.0.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 0")
            )
        );

        live.handle(EngineCommand::SyncBefore {
            session,
            before_seq: 4,
            after: HistoryCursor {
                seq: second.2,
                hash: second.3,
            },
            limit: 2,
            tool_content: true,
            complete: false,
        });
        assert_eq!(live.history_generation[&session], base_generation);
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let backward = loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    events: items,
                    complete,
                    base_seq,
                    next_seq,
                    reset,
                    ..
                }) => break (items, complete, base_seq, next_seq, reset),
                Ok(_) => continue,
                Err(error) => panic!("missing backward history: {error}"),
            }
        };
        assert!(!backward.4);
        assert!(!backward.1);
        assert_eq!(backward.2, 2);
        assert_eq!(backward.3, second.2);
        assert!(
            backward.0.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 1")
            )
        );

        live.handle(EngineCommand::SyncBefore {
            session,
            before_seq: backward.2,
            after: HistoryCursor {
                seq: second.2,
                hash: second.3,
            },
            limit: 2,
            tool_content: true,
            complete: false,
        });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let beginning = loop {
            match events.try_recv() {
                Ok(EngineEvent::History {
                    events: items,
                    complete,
                    base_seq,
                    ..
                }) => break (items, complete, base_seq),
                Ok(_) => continue,
                Err(error) => panic!("missing first history chunk: {error}"),
            }
        };
        assert!(beginning.1);
        assert_eq!(beginning.2, 0);
        assert!(
            beginning.0.iter().any(
                |event| matches!(event, AgentEvent::UserMessage(text) if text == "question 0")
            )
        );
    }

    #[tokio::test]
    async fn moving_a_session_switches_it_to_the_project_workspace() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let account = AccountSlot::CodexMain.id();
        let session = SessionId::random();
        let original = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: target.path().to_owned(),
                name: "target".into(),
            },
        );
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "Move me".into(),
                    cwd: original.path().to_owned(),
                    branch: Some("worktree-branch".into()),
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: true,
                    parent: None,
                },
                account,
                native: None,
                source: None,
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::MoveSession { session, project });

        assert!(matches!(
            events.try_recv(),
            Ok(EngineEvent::SessionUpserted(meta))
                if meta.id == session
                    && meta.project == project
                    && meta.cwd == target.path()
                    && meta.branch.is_none()
                    && !meta.worktree
        ));
    }

    fn codex_rewind_fixture(
        live: &mut Live,
        dir: &Path,
    ) -> (SessionId, PathBuf, std::sync::Arc<PathBuf>) {
        let account = AccountSlot::CodexMain.id();
        let cwd = dir.join("workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        let rollout = dir.join("rollout-native-1.jsonl");
        let user = |text: &str| {
            serde_json::json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": text }]
                }
            })
        };
        let rows = [
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": "native-1", "cwd": cwd }
            }),
            serde_json::json!({
                "type": "turn_context",
                "payload": { "turn_id": "turn-1", "cwd": cwd }
            }),
            user("first"),
            serde_json::json!({
                "type": "turn_context",
                "payload": { "turn_id": "turn-2", "cwd": cwd }
            }),
            user("second"),
        ];
        std::fs::write(
            &rollout,
            rows.iter()
                .map(|row| row.to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let session = SessionId::random();
        live.sessions.insert(
            session,
            Entry {
                meta: SessionMeta {
                    id: session,
                    account,
                    project: ProjectId::random(),
                    title: "Rewind me".into(),
                    cwd: cwd.clone(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account,
                native: Some("native-1".into()),
                source: Some(Source::Codex(rollout.clone())),
                fork: None,
                history_cutoff: None,
            },
        );
        (session, rollout, std::sync::Arc::new(cwd))
    }

    #[test]
    fn cleared_native_sessions_are_not_rediscovered() {
        let (_data, mut live, _events, _notices) = test_live(pending_connector());
        let dir = tempfile::tempdir().unwrap();
        let (session, rollout, cwd) = codex_rewind_fixture(&mut live, dir.path());
        live.handle(EngineCommand::ClearSession { session });
        assert!(live.cleared_native.contains("native-1"));
        assert!(cleared_native_path(&live.data, "native-1").exists());
        let other = cleared_native_path(&live.data, "native-2");
        std::fs::write(&other, "native-2").unwrap();
        let loaded = load_cleared_native(&live.data);
        assert!(loaded.contains("native-1"));
        assert!(loaded.contains("native-2"));

        let found = Found {
            account: AccountRef {
                id: AccountSlot::CodexMain.id(),
                provider: ProviderId::Codex,
                slug: "codex".into(),
            },
            native_id: "native-1".into(),
            title: "old".into(),
            cwd: cwd.as_ref().clone(),
            updated_at: Utc::now(),
            source: Source::Codex(rollout),
        };
        let rediscovered = found.session_id();
        live.upsert(found);
        assert!(!live.sessions.contains_key(&rediscovered));
        assert!(live.sessions[&session].source.is_none());
    }

    fn pending_connector() -> Connector {
        std::sync::Arc::new(|_| {
            Box::pin(async { std::future::pending().await }) as crate::agent::ConnectFuture
        })
    }

    fn failing_connector() -> Connector {
        std::sync::Arc::new(|_| {
            Box::pin(async { Err("connect failed".to_owned()) }) as crate::agent::ConnectFuture
        })
    }

    #[tokio::test]
    async fn rewind_success_binds_the_fork_and_supersedes_the_original_thread() {
        let (_data, mut live, mut events, _notices) = test_live(pending_connector());
        let workspace = tempfile::tempdir().unwrap();
        let (session, _, _) = codex_rewind_fixture(&mut live, workspace.path());

        live.revert_session(session, 1, 2, RevertScope::ConversationOnly);
        assert_eq!(live.sessions[&session].native, None);
        assert!(live.sessions[&session].fork.is_some());
        assert!(live.reverting.contains_key(&session));

        live.handle_notice(SessionNotice::Bound {
            session,
            native_id: "fork-thread".into(),
        });

        let entry = &live.sessions[&session];
        assert_eq!(entry.native.as_deref(), Some("fork-thread"));
        assert!(entry.fork.is_none());
        assert!(!live.reverting.contains_key(&session));
        assert_eq!(
            live.superseded.get(&(entry.account, "native-1".into())),
            Some(&session)
        );
        assert!(events.try_recv().is_ok_and(|event| matches!(
            event,
            EngineEvent::SessionBound {
                session: id,
                native_id,
                resume_session,
            } if id == session
                && native_id == "fork-thread"
                && resume_session == history::session_id("codex-main", "fork-thread")
        )));
        assert!(events.try_recv().is_ok_and(|event| matches!(
            event,
            EngineEvent::SessionReverted { session: id, turn: 1 } if id == session
        )));
    }

    #[tokio::test]
    async fn rewind_connect_failure_restores_the_original_thread() {
        let (_data, mut live, mut events, mut notices) = test_live(failing_connector());
        let workspace = tempfile::tempdir().unwrap();
        let (session, _, _) = codex_rewind_fixture(&mut live, workspace.path());

        live.revert_session(session, 1, 2, RevertScope::ConversationOnly);
        let notice = tokio::time::timeout(Duration::from_secs(2), notices.recv())
            .await
            .expect("the failed connector reports disconnect")
            .expect("the notice channel stays open");
        assert!(matches!(notice, SessionNotice::Disconnected { session: id } if id == session));
        live.handle_notice(notice);

        let entry = &live.sessions[&session];
        assert_eq!(entry.native.as_deref(), Some("native-1"));
        assert!(entry.fork.is_none());
        assert!(entry.history_cutoff.is_none());
        assert!(!live.reverting.contains_key(&session));
        let mut saw_restore_notice = false;
        while let Ok(event) = events.try_recv() {
            assert!(!matches!(event, EngineEvent::SessionRemoved(id) if id == session));
            if let EngineEvent::Notice(notice) = event {
                saw_restore_notice |= notice.text.contains("original conversation was restored");
            }
        }
        assert!(saw_restore_notice);
    }

    #[tokio::test]
    async fn rewind_without_a_native_checkpoint_keeps_the_original_thread() {
        let (_data, mut live, mut events, _notices) = test_live(pending_connector());
        let workspace = tempfile::tempdir().unwrap();
        let (session, _, _) = codex_rewind_fixture(&mut live, workspace.path());

        live.revert_session(session, 2, 2, RevertScope::ConversationOnly);

        let entry = &live.sessions[&session];
        assert_eq!(entry.native.as_deref(), Some("native-1"));
        assert!(entry.fork.is_none());
        assert!(live.reverting.is_empty());
        assert!(live.agents.is_empty());
        assert!(events.try_recv().is_ok_and(|event| matches!(
            event,
            EngineEvent::Notice(notice) if notice.text.contains("does not expose a native checkpoint")
        )));
    }

    #[test]
    fn resuming_uses_each_cli_and_the_account_profile() {
        let (_data, profiles) = profiles();
        let codex = native_session(
            &profiles,
            AccountSlot::CodexAlt.id(),
            Some("abc"),
            Some("go on"),
        )
        .unwrap();
        assert_eq!(codex.program, "codex");
        assert_eq!(codex.args[2..], ["resume", "abc", "go on"]);
        assert_eq!(codex.env[0].0, "CODEX_HOME");
        let claude =
            native_session(&profiles, AccountSlot::ClaudeMain.id(), Some("5f0c"), None).unwrap();
        assert_eq!(claude.args, ["--resume", "5f0c"]);
        assert_eq!(claude.env[0].0, "CLAUDE_CONFIG_DIR");
        let devin = native_session(
            &profiles,
            AccountSlot::DevinMain.id(),
            None,
            Some("plan it"),
        )
        .unwrap();
        assert_eq!(devin.args, ["--", "plan it"]);
    }

    #[test]
    fn a_finished_devin_swap_moves_the_new_login_and_restores_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("credentials.toml");
        let backup = dir.path().join(DEVIN_BACKUP);
        let target = dir.path().join("alt");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(&backup, "main").unwrap();
        std::fs::write(&cli, "alt").unwrap();
        let owner = dir.path().join(DEVIN_SWAP_OWNER);
        std::fs::write(&owner, std::process::id().to_string()).unwrap();
        finish_swap(&Swap {
            cli: cli.clone(),
            backup: backup.clone(),
            owner: owner.clone(),
            target: target.clone(),
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "main");
        assert_eq!(
            std::fs::read_to_string(target.join("credentials.toml")).unwrap(),
            "alt"
        );
        assert!(!backup.exists());
        assert!(!owner.exists());
    }

    #[test]
    fn devin_swap_owner_marks_only_live_sign_ins() {
        let dir = tempfile::tempdir().unwrap();
        let owner = dir
            .path()
            .join("missing")
            .join("devin")
            .join(DEVIN_SWAP_OWNER);
        create_devin_swap_owner(&owner).unwrap();
        assert!(devin_swap_owner_alive(&owner));
        std::fs::write(&owner, "not-a-pid").unwrap();
        assert!(!devin_swap_owner_alive(&owner));
    }

    #[test]
    fn project_prompt_commands_read_markdown_files() {
        let dir = tempfile::tempdir().unwrap();
        let commands = dir.path().join(".hyperlattice/commands");
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(
            commands.join("audit.md"),
            "---\r\ndescription: Audit a change\r\n---\r\nAudit $ARGUMENTS carefully\n----\n",
        )
        .unwrap();
        let found = prompt_commands(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "audit");
        assert_eq!(found[0].description, "Audit a change");
        assert_eq!(found[0].prompt, "Audit $ARGUMENTS carefully\n----");
        std::fs::write(commands.join("plain.md"), "---\ndescription: Plain\n---").unwrap();
        let found = prompt_commands(dir.path());
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn an_abandoned_devin_swap_still_restores_the_old_login() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("credentials.toml");
        let backup = dir.path().join(DEVIN_BACKUP);
        std::fs::write(&backup, "main").unwrap();
        let result = finish_swap(&Swap {
            cli: cli.clone(),
            backup,
            owner: dir.path().join(DEVIN_SWAP_OWNER),
            target: dir.path().to_owned(),
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "main");
    }

    type Spawned = (&'static str, PathBuf, AgentCommand);

    fn recording_connector() -> (Connector, mpsc::UnboundedReceiver<Spawned>) {
        let (sender, receiver) = mpsc::unbounded_channel();
        let connector: Connector = std::sync::Arc::new(move |spec: &LaunchSpec| {
            let command = spec.command.clone().expect("a runnable agent command");
            let _ = sender.send((spec.label, spec.cwd.clone(), command));
            Box::pin(async { Err("recorded".to_owned()) })
        });
        (connector, receiver)
    }

    async fn runs_in_app(
        engine: &mut EngineHandle,
        spawned: &mut mpsc::UnboundedReceiver<Spawned>,
        session: SessionId,
    ) -> Spawned {
        loop {
            match engine.events.recv().await {
                Some(EngineEvent::Launch(launch)) => {
                    panic!(
                        "a prompt must stay in Hyperlattice, not launch {}",
                        launch.program
                    )
                }
                Some(EngineEvent::Agent {
                    session: id,
                    event: AgentEvent::Error(error),
                }) if id == session => {
                    assert_eq!(error.message, "recorded");
                    break;
                }
                Some(_) => {}
                None => panic!("the engine stopped"),
            }
        }
        let mut last = spawned.recv().await.expect("the prompt started an agent");
        while let Ok(next) = spawned.try_recv() {
            last = next;
        }
        last
    }

    #[tokio::test]
    async fn a_new_chat_starts_its_agent_before_the_first_prompt_without_an_error() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected snapshot");
        };
        let commands_dir = workspace.path().join(".hyperlattice/commands");
        std::fs::create_dir_all(&commands_dir).unwrap();
        std::fs::write(commands_dir.join("audit.md"), "Audit $ARGUMENTS").unwrap();
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project: snapshot.workspace.unwrap(),
            })
            .unwrap();
        let (label, _, _) = spawned.recv().await.expect("the new chat started an agent");
        assert_eq!(label, "Codex");
        let quiet = tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                match engine.events.recv().await {
                    Some(EngineEvent::Agent {
                        event: AgentEvent::Error(error),
                        ..
                    }) => return Some(error.message),
                    Some(EngineEvent::PromptCommands { commands, .. }) => {
                        assert_eq!(commands.len(), 1);
                        assert_eq!(commands[0].name, "audit");
                    }
                    Some(EngineEvent::SessionStatus { status, .. })
                        if status != SessionStatus::Idle =>
                    {
                        return Some(format!("{status:?}"));
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await;
        assert!(
            matches!(quiet, Err(_) | Ok(None)),
            "a warm start must not touch the chat: {quiet:?}"
        );
    }

    async fn snapshot_after_start(data: &Path) -> (EngineHandle, Snapshot) {
        let mut engine = spawn_with(
            LiveOptions {
                data: data.to_owned(),
                adopt: false,
                workspace: None,
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            pending_connector(),
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected a snapshot first");
        };
        (engine, snapshot)
    }

    async fn upserted(engine: &mut EngineHandle, session: SessionId) -> SessionMeta {
        loop {
            match engine.events.recv().await {
                Some(EngineEvent::SessionUpserted(meta)) if meta.id == session => return meta,
                Some(_) => {}
                None => panic!("the engine stopped"),
            }
        }
    }

    async fn archive_order(engine: &mut EngineHandle, expected_len: usize) -> Vec<SessionId> {
        loop {
            match engine.events.recv().await {
                Some(EngineEvent::ArchiveOrder { sessions }) if sessions.len() == expected_len => {
                    return sessions;
                }
                Some(_) => {}
                None => panic!("the engine stopped"),
            }
        }
    }

    #[tokio::test]
    async fn archived_chats_stay_archived_across_restarts_until_unarchived() {
        let data = tempfile::tempdir().unwrap();
        let home = Profiles::load(data.path().to_owned(), false)
            .directory(AccountSlot::CodexMain.id())
            .unwrap();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        for native in ["keep", "hide"] {
            std::fs::write(
                day.join(format!("rollout-2026-11-29T10-00-00-{native}.jsonl")),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{native}","cwd":"/code/api"}}}}"#
                ),
            )
            .unwrap();
        }
        let archived = |snapshot: &Snapshot| -> Vec<(String, bool)> {
            let mut sessions: Vec<_> = snapshot
                .sessions
                .iter()
                .map(|meta| (meta.id.to_string(), meta.archived))
                .collect();
            sessions.sort();
            sessions
        };
        let session_of = |snapshot: &Snapshot, native: &str| {
            let slug = Profiles::load(data.path().to_owned(), false)
                .get(AccountSlot::CodexMain.id())
                .unwrap()
                .slug
                .clone();
            let id = history::session_id(&slug, native);
            assert!(snapshot.sessions.iter().any(|meta| meta.id == id));
            id
        };

        let (mut engine, snapshot) = snapshot_after_start(data.path()).await;
        assert_eq!(snapshot.sessions.len(), 2);
        assert!(snapshot.sessions.iter().all(|meta| !meta.archived));
        let hide = session_of(&snapshot, "hide");
        let keep = session_of(&snapshot, "keep");
        engine
            .commands
            .send(EngineCommand::ArchiveSession { session: hide })
            .unwrap();
        assert!(upserted(&mut engine, hide).await.archived);
        engine.commands.send(EngineCommand::Shutdown).unwrap();
        drop(engine);

        let (mut engine, snapshot) = snapshot_after_start(data.path()).await;
        let mut expected = vec![(hide.to_string(), true), (keep.to_string(), false)];
        expected.sort();
        assert_eq!(archived(&snapshot), expected);
        engine
            .commands
            .send(EngineCommand::UnarchiveSession { session: hide })
            .unwrap();
        assert!(!upserted(&mut engine, hide).await.archived);
        engine.commands.send(EngineCommand::Shutdown).unwrap();
        drop(engine);

        let (_engine, snapshot) = snapshot_after_start(data.path()).await;
        assert!(snapshot.sessions.iter().all(|meta| !meta.archived));
    }

    #[tokio::test]
    async fn two_engines_sharing_a_data_dir_keep_each_others_archives() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        for native in ["first", "second"] {
            std::fs::write(
                day.join(format!("rollout-2026-11-29T10-00-00-{native}.jsonl")),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{native}","cwd":"/code/api"}}}}"#
                ),
            )
            .unwrap();
        }
        let first = history::session_id(&slug, "first");
        let second = history::session_id(&slug, "second");

        let (mut one, _) = snapshot_after_start(data.path()).await;
        let (mut two, _) = snapshot_after_start(data.path()).await;
        one.commands
            .send(EngineCommand::ArchiveSession { session: first })
            .unwrap();
        assert!(upserted(&mut one, first).await.archived);
        assert_eq!(archive_order(&mut one, 1).await, [first]);
        two.commands
            .send(EngineCommand::ArchiveSession { session: second })
            .unwrap();
        assert!(upserted(&mut two, second).await.archived);
        assert_eq!(archive_order(&mut two, 2).await, [first, second]);
        two.commands
            .send(EngineCommand::UnarchiveSession { session: first })
            .unwrap();
        assert!(!upserted(&mut two, first).await.archived);
        assert_eq!(archive_order(&mut two, 1).await, [second]);
        two.commands
            .send(EngineCommand::ArchiveSession { session: first })
            .unwrap();
        assert!(upserted(&mut two, first).await.archived);
        assert_eq!(archive_order(&mut two, 2).await, [second, first]);
        drop(one);
        drop(two);

        let (_engine, snapshot) = snapshot_after_start(data.path()).await;
        assert!(snapshot.sessions.iter().all(|meta| meta.archived));
        assert_eq!(snapshot.archive_order, [second, first]);
    }

    #[tokio::test]
    async fn archive_order_keeps_unbound_chats_in_archive_recency_order() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        for native in ["native-one", "native-two"] {
            std::fs::write(
                day.join(format!("rollout-2026-11-29T10-00-00-{native}.jsonl")),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{native}","cwd":"/code/api"}}}}"#
                ),
            )
            .unwrap();
        }
        let native_one = history::session_id(&slug, "native-one");
        let native_two = history::session_id(&slug, "native-two");
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected a snapshot first");
        };
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project: snapshot.workspace.unwrap(),
            })
            .unwrap();
        let unbound = loop {
            match engine.events.recv().await {
                Some(EngineEvent::SessionUpserted(meta)) => break meta.id,
                Some(_) => {}
                None => panic!("the engine stopped"),
            }
        };
        let _ = spawned.try_recv();
        for session in [native_one, unbound, native_two] {
            engine
                .commands
                .send(EngineCommand::ArchiveSession { session })
                .unwrap();
            assert!(upserted(&mut engine, session).await.archived);
        }
        assert_eq!(
            archive_order(&mut engine, 3).await,
            [native_one, unbound, native_two]
        );
        engine.commands.send(EngineCommand::Shutdown).unwrap();
    }

    #[tokio::test]
    async fn archive_order_preserves_unbound_positions_when_native_order_changes() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        for native in ["native-one", "native-two"] {
            std::fs::write(
                day.join(format!("rollout-2026-11-29T10-00-00-{native}.jsonl")),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{native}","cwd":"/code/api"}}}}"#
                ),
            )
            .unwrap();
        }
        let native_one = history::session_id(&slug, "native-one");
        let native_two = history::session_id(&slug, "native-two");
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected a snapshot first");
        };
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project: snapshot.workspace.unwrap(),
            })
            .unwrap();
        let unbound = loop {
            match engine.events.recv().await {
                Some(EngineEvent::SessionUpserted(meta)) => break meta.id,
                Some(_) => {}
                None => panic!("the engine stopped"),
            }
        };
        let _ = spawned.try_recv();
        for session in [native_one, unbound, native_two] {
            engine
                .commands
                .send(EngineCommand::ArchiveSession { session })
                .unwrap();
            assert!(upserted(&mut engine, session).await.archived);
        }
        assert_eq!(
            archive_order(&mut engine, 3).await,
            [native_one, unbound, native_two]
        );

        let (mut other, _) = snapshot_after_start(data.path()).await;
        other
            .commands
            .send(EngineCommand::UnarchiveSession {
                session: native_one,
            })
            .unwrap();
        assert!(!upserted(&mut other, native_one).await.archived);
        assert_eq!(archive_order(&mut other, 1).await, [native_two]);
        other
            .commands
            .send(EngineCommand::ArchiveSession {
                session: native_one,
            })
            .unwrap();
        assert!(upserted(&mut other, native_one).await.archived);
        assert_eq!(archive_order(&mut other, 2).await, [native_two, native_one]);
        other.commands.send(EngineCommand::Shutdown).unwrap();
        drop(other);

        engine
            .commands
            .send(EngineCommand::ArchiveSession {
                session: native_one,
            })
            .unwrap();
        assert!(upserted(&mut engine, native_one).await.archived);
        assert_eq!(
            archive_order(&mut engine, 3).await,
            [native_two, unbound, native_one]
        );
        engine.commands.send(EngineCommand::Shutdown).unwrap();
    }

    #[tokio::test]
    async fn archive_order_inserts_newly_seen_native_archives_without_displacing_unbound_chats() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        for native in ["native-one", "native-two"] {
            std::fs::write(
                day.join(format!("rollout-2026-11-29T10-00-00-{native}.jsonl")),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{native}","cwd":"/code/api"}}}}"#
                ),
            )
            .unwrap();
        }
        let native_one = history::session_id(&slug, "native-one");
        let native_two = history::session_id(&slug, "native-two");
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected a snapshot first");
        };
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project: snapshot.workspace.unwrap(),
            })
            .unwrap();
        let unbound = loop {
            match engine.events.recv().await {
                Some(EngineEvent::SessionUpserted(meta)) => break meta.id,
                Some(_) => {}
                None => panic!("the engine stopped"),
            }
        };
        let _ = spawned.try_recv();
        for session in [native_one, unbound] {
            engine
                .commands
                .send(EngineCommand::ArchiveSession { session })
                .unwrap();
            assert!(upserted(&mut engine, session).await.archived);
        }
        assert_eq!(archive_order(&mut engine, 2).await, [native_one, unbound]);

        std::fs::write(
            data.path().join(ARCHIVED_FILE),
            "[\"native-two\", \"native-one\"]",
        )
        .unwrap();
        engine
            .commands
            .send(EngineCommand::ArchiveSession {
                session: native_two,
            })
            .unwrap();
        assert!(upserted(&mut engine, native_two).await.archived);
        assert_eq!(
            archive_order(&mut engine, 3).await,
            [native_two, native_one, unbound]
        );
        engine.commands.send(EngineCommand::Shutdown).unwrap();
    }

    #[tokio::test]
    async fn archive_order_does_not_revive_session_unarchived_in_another_engine() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        for native in ["s1", "s2", "s3"] {
            std::fs::write(
                day.join(format!("rollout-2026-11-29T10-00-00-{native}.jsonl")),
                format!(
                    r#"{{"type":"session_meta","payload":{{"id":"{native}","cwd":"/code/api"}}}}"#
                ),
            )
            .unwrap();
        }
        let s1 = history::session_id(&slug, "s1");
        let s2 = history::session_id(&slug, "s2");
        let s3 = history::session_id(&slug, "s3");

        let (mut engine_a, _) = snapshot_after_start(data.path()).await;
        let (mut engine_b, _) = snapshot_after_start(data.path()).await;

        for session in [s1, s2] {
            engine_a
                .commands
                .send(EngineCommand::ArchiveSession { session })
                .unwrap();
            assert!(upserted(&mut engine_a, session).await.archived);
        }
        assert_eq!(archive_order(&mut engine_a, 2).await, [s1, s2]);

        engine_b
            .commands
            .send(EngineCommand::UnarchiveSession { session: s1 })
            .unwrap();
        assert!(!upserted(&mut engine_b, s1).await.archived);
        assert_eq!(archive_order(&mut engine_b, 1).await, [s2]);

        engine_a
            .commands
            .send(EngineCommand::ArchiveSession { session: s3 })
            .unwrap();
        let mut saw_s1_unarchived = false;
        let mut saw_s3_archived = false;
        let order = loop {
            match engine_a.events.recv().await {
                Some(EngineEvent::SessionUpserted(meta)) if meta.id == s1 => {
                    assert!(!meta.archived);
                    saw_s1_unarchived = true;
                }
                Some(EngineEvent::SessionUpserted(meta)) if meta.id == s3 => {
                    assert!(meta.archived);
                    saw_s3_archived = true;
                }
                Some(EngineEvent::ArchiveOrder { sessions }) => break sessions,
                Some(_) => {}
                None => panic!("the engine stopped before emitting ArchiveOrder"),
            }
        };
        assert!(saw_s1_unarchived);
        assert!(saw_s3_archived);
        assert_eq!(order, [s2, s3]);

        engine_a.commands.send(EngineCommand::Shutdown).unwrap();
        engine_b.commands.send(EngineCommand::Shutdown).unwrap();
        drop(engine_a);
        drop(engine_b);

        let (_restarted, snapshot) = snapshot_after_start(data.path()).await;
        assert_eq!(snapshot.archive_order, [s2, s3]);
        assert!(
            !snapshot
                .sessions
                .iter()
                .find(|meta| meta.id == s1)
                .unwrap()
                .archived
        );
    }

    #[test]
    fn post_startup_rescan_reconciles_and_emits_persisted_archive_order() {
        let (connector, _spawned) = recording_connector();
        let (data, mut live, mut events, _notices) = test_live(connector);
        std::fs::write(
            data.path().join(ARCHIVED_FILE),
            "[\"native-one\", \"native-two\"]",
        )
        .unwrap();
        live.archived = load_archived(data.path());
        live.rebuild_archive_order();

        let (unbound, account_id) = insert_test_session(&mut live, 9001);
        live.set_archived(unbound, true);
        while events.try_recv().is_ok() {}

        let account = live.account_ref(account_id).unwrap();
        let make_found = |native: &str| history::Found {
            account: account.clone(),
            native_id: native.into(),
            title: native.into(),
            cwd: PathBuf::from("/code/api"),
            updated_at: Utc::now(),
            source: history::Source::Codex(PathBuf::new()),
        };
        let found_two = make_found("native-two");
        let found_one = make_found("native-one");
        let native_one = found_one.session_id();
        let native_two = found_two.session_id();

        live.complete(Job::Rescan {
            found: vec![found_two, found_one],
            after: None,
        });

        let mut last_order = None;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::ArchiveOrder { sessions } = event {
                last_order = Some(sessions);
            }
        }
        assert_eq!(last_order, Some(vec![native_one, native_two, unbound]));

        // Simulate another engine unarchiving native-one and archiving native-three.
        std::fs::write(
            data.path().join(ARCHIVED_FILE),
            "[\"native-two\", \"native-three\"]",
        )
        .unwrap();
        let found_three = make_found("native-three");
        let native_three = found_three.session_id();
        live.complete(Job::Rescan {
            found: vec![found_three],
            after: None,
        });

        let mut saw_one_unarchived = false;
        let mut last_order = None;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::SessionUpserted(meta) if meta.id == native_one => {
                    assert!(!meta.archived);
                    saw_one_unarchived = true;
                }
                EngineEvent::ArchiveOrder { sessions } => last_order = Some(sessions),
                _ => {}
            }
        }
        assert!(saw_one_unarchived);
        assert_eq!(last_order, Some(vec![native_two, unbound, native_three]));
    }

    #[test]
    fn removing_or_deleting_sessions_prunes_live_archive_order() {
        let (connector, _spawned) = recording_connector();
        let (_data, mut live, _events, _notices) = test_live(connector);

        let (deleted, _) = insert_test_session(&mut live, 9101);
        let (project_session, _) = insert_test_session(&mut live, 9102);
        let (failed_fork, _) = insert_test_session(&mut live, 9103);
        let project = ProjectId::from_u128(9104);
        live.sessions
            .get_mut(&project_session)
            .unwrap()
            .meta
            .project = project;
        live.sessions.get_mut(&failed_fork).unwrap().fork = Some(ForkLaunch {
            thread_id: "parent-native".into(),
            before_turn_id: None,
        });

        for session in [deleted, project_session, failed_fork] {
            live.set_archived(session, true);
        }
        assert_eq!(
            live.archive_order(),
            vec![deleted, project_session, failed_fork]
        );

        live.handle(EngineCommand::DeleteSession { session: deleted });
        assert!(
            !live
                .archive_order_runtime
                .contains(&ArchiveOrderEntry::Session(deleted))
        );
        assert_eq!(live.archive_order(), vec![project_session, failed_fork]);

        live.handle(EngineCommand::RemoveProject { project });
        assert!(
            !live
                .archive_order_runtime
                .contains(&ArchiveOrderEntry::Session(project_session))
        );
        assert_eq!(live.archive_order(), vec![failed_fork]);

        live.notice_disconnected(failed_fork);
        assert!(
            !live
                .archive_order_runtime
                .contains(&ArchiveOrderEntry::Session(failed_fork))
        );
        assert!(live.archive_order().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_archive_file_is_not_overwritten() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-11-29T10-00-00-only.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"only","cwd":"/code/api"}}"#,
        )
        .unwrap();
        let file = data.path().join(ARCHIVED_FILE);
        std::fs::write(&file, "[\"other\"").unwrap();
        let session = history::session_id(&slug, "only");

        let (mut engine, _) = snapshot_after_start(data.path()).await;
        for command in [
            EngineCommand::ArchiveSession { session },
            EngineCommand::UnarchiveSession { session },
        ] {
            engine.commands.send(command).unwrap();
            loop {
                match engine.events.recv().await {
                    Some(EngineEvent::Notice(notice)) => {
                        assert_eq!(notice.level, NoticeLevel::Warning);
                        break;
                    }
                    Some(EngineEvent::SessionUpserted(meta)) if meta.id == session => {
                        panic!("changed the archive without reporting the unreadable file")
                    }
                    Some(_) => {}
                    None => panic!("the engine stopped"),
                }
            }
            upserted(&mut engine, session).await;
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[\"other\"");
    }

    #[tokio::test]
    async fn a_failed_archive_save_is_reported() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let home = profiles.directory(AccountSlot::CodexMain.id()).unwrap();
        let slug = profiles
            .get(AccountSlot::CodexMain.id())
            .unwrap()
            .slug
            .clone();
        let day = home.join("sessions/2026/11/29");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-11-29T10-00-00-only.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"only","cwd":"/code/api"}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(data.path().join(ARCHIVED_FILE).join("blocked")).unwrap();
        let session = history::session_id(&slug, "only");

        let (mut engine, _) = snapshot_after_start(data.path()).await;
        for _ in 0..2 {
            engine
                .commands
                .send(EngineCommand::ArchiveSession { session })
                .unwrap();
            loop {
                match engine.events.recv().await {
                    Some(EngineEvent::Notice(notice)) => {
                        assert_eq!(notice.level, NoticeLevel::Warning);
                        break;
                    }
                    Some(EngineEvent::SessionUpserted(meta)) if meta.id == session => {
                        panic!("archived without reporting the failed save")
                    }
                    Some(_) => {}
                    None => panic!("the engine stopped"),
                }
            }
            assert!(upserted(&mut engine, session).await.archived);
        }
    }

    #[test]
    fn saved_agent_options_replace_the_defaults_at_startup() {
        let data = tempfile::tempdir().unwrap();
        let account = AccountSlot::CodexMain.id();
        let saved = vec![SavedOptions {
            account,
            models: vec![ModelInfo {
                id: "gpt-real".into(),
                label: "GPT Real".into(),
                efforts: Vec::new(),
            }],
            modes: Vec::new(),
            efforts: vec!["low".into(), "max".into()],
        }];
        std::fs::write(
            data.path().join(OPTIONS_FILE),
            serde_json::to_string(&saved).unwrap(),
        )
        .unwrap();
        let mut caps = HashMap::from([(account, capabilities(ProviderId::Codex))]);
        assert!(!caps[&account].models.is_empty());
        assert_ne!(caps[&account].models[0].id, "gpt-real");
        load_options(data.path(), &mut caps);
        assert_eq!(caps[&account].models[0].id, "gpt-real");
        assert_eq!(caps[&account].efforts, ["low", "max"]);
        assert!(!caps[&account].modes.is_empty());
    }

    #[tokio::test]
    async fn starts_with_every_account_and_the_launch_folder() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected a snapshot first");
        };
        assert_eq!(snapshot.accounts.len(), AccountSlot::ALL.len());
        assert_eq!(snapshot.usage.len(), AccountSlot::ALL.len());
        assert!(snapshot.sessions.is_empty());
        let project = snapshot.workspace.expect("the launch folder is a project");
        assert_eq!(snapshot.projects[0].root, workspace.path());
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project,
            })
            .unwrap();
        let draft = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: draft.id,
                text: "fix the build".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let (label, cwd, command) = runs_in_app(&mut engine, &mut spawned, draft.id).await;
        assert_eq!(label, "Codex");
        assert_eq!(cwd, workspace.path());
        let (program, args) = &command.programs[0];
        assert_eq!(program, "codex");
        assert_eq!(args[0], "app-server");
        assert!(command.env.iter().any(|(key, _)| key == "CODEX_HOME"));
    }

    #[tokio::test]
    async fn switching_account_updates_draft_in_place_and_runs_the_new_account_in_app() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected snapshot");
        };
        let project = snapshot.workspace.unwrap();
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project,
            })
            .unwrap();
        let draft = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::SwitchAccount {
                session: draft.id,
                account: AccountSlot::ClaudeMain.id(),
            })
            .unwrap();
        let switched = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        assert_eq!(switched.id, draft.id);
        assert_eq!(switched.account, AccountSlot::ClaudeMain.id());
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: draft.id,
                text: "hello claude".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let (label, _, command) = runs_in_app(&mut engine, &mut spawned, draft.id).await;
        assert_eq!(label, "Claude Code");
        let programs: Vec<&str> = command
            .programs
            .iter()
            .map(|(program, _)| program.as_str())
            .collect();
        assert_eq!(programs, ["claude-agent-acp", "npx"]);
        assert_eq!(command.programs[1].1, ["-y", CLAUDE_ACP]);
    }

    #[tokio::test]
    async fn devin_prompt_runs_in_app_with_streaming_tools_and_permissions_without_launch() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1 }
            }))
            .await;
            let created = peer.read().await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "devin-native-42" }
            }))
            .await;
            let prompt = peer.read().await;
            assert_eq!(prompt["method"], "session/prompt");
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-native-42",
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc-1",
                        "title": "Run cargo test",
                        "kind": "execute",
                        "status": "pending"
                    }
                }
            }))
            .await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": 55,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "devin-native-42",
                    "toolCall": { "toolCallId": "tc-1", "title": "Run cargo test?" },
                    "options": [
                        { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" }
                    ]
                }
            }))
            .await;
            let perm = peer.read().await;
            assert_eq!(perm["id"], 55);
            assert_eq!(perm["result"]["outcome"]["optionId"], "allow-once");
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-native-42",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "All green in-app." }
                    }
                }
            }))
            .await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "end_turn" }
            }))
            .await;
        });

        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected snapshot");
        };
        let project = snapshot.workspace.unwrap();
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::DevinMain.id(),
                project,
            })
            .unwrap();
        let draft = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: draft.id,
                text: "run tests".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut saw_tool = false;
        let mut saw_text = false;
        let mut saw_turn_end = false;
        let mut saw_idle = false;
        let mut upserts = 0usize;
        while let Some(event) = engine.events.recv().await {
            match event {
                EngineEvent::Launch(_) => panic!("Devin prompt must not emit EngineEvent::Launch"),
                EngineEvent::SessionUpserted(meta) if meta.id == draft.id => {
                    upserts += 1;
                }
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::ToolCall(call),
                } if session == draft.id => {
                    assert_eq!(call.id, hl_core::ToolCallId::new("tc-1"));
                    saw_tool = true;
                }
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::PermissionRequest { id, .. },
                } if session == draft.id => {
                    engine
                        .commands
                        .send(EngineCommand::RespondPermission {
                            session: draft.id,
                            request: id,
                            option: "allow-once".into(),
                        })
                        .unwrap();
                }
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::TextDelta(text),
                } if session == draft.id => {
                    assert_eq!(text, "All green in-app.");
                    saw_text = true;
                }
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
                } if session == draft.id => {
                    saw_turn_end = true;
                }
                EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::Idle,
                } if session == draft.id && saw_turn_end => {
                    saw_idle = true;
                }
                _ => {}
            }
            if saw_idle && upserts >= 2 {
                break;
            }
        }
        assert!(saw_tool);
        assert!(saw_text);
        assert!(saw_turn_end);

        engine
            .commands
            .send(EngineCommand::OpenInCli { session: draft.id })
            .unwrap();
        let launch = loop {
            if let Some(EngineEvent::Launch(launch)) = engine.events.recv().await {
                break launch;
            }
        };
        assert_eq!(launch.program, "devin");
        assert!(
            launch
                .args
                .windows(2)
                .any(|w| w == ["-r", "devin-native-42"])
        );
    }

    #[tokio::test]
    async fn devin_cancel_turn_cancels_active_in_app_turn() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let connector = mock_connector(Vec::new(), |_, mut peer| async move {
            let init = peer.read().await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": init["id"],
                "result": { "protocolVersion": 1 }
            }))
            .await;
            let created = peer.read().await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": created["id"],
                "result": { "sessionId": "devin-cancel-live" }
            }))
            .await;
            let prompt = peer.read().await;
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": "devin-cancel-live",
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "working..." }
                    }
                }
            }))
            .await;
            let cancel = peer.read().await;
            assert_eq!(cancel["method"], "session/cancel");
            peer.send(serde_json::json!({
                "jsonrpc": "2.0",
                "id": prompt["id"],
                "result": { "stopReason": "cancelled" }
            }))
            .await;
        });

        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected snapshot");
        };
        let project = snapshot.workspace.unwrap();
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::DevinMain.id(),
                project,
            })
            .unwrap();
        let draft = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: draft.id,
                text: "slow task".into(),
                attachments: Vec::new(),
            })
            .unwrap();

        let mut saw_cancelled = false;
        while let Some(event) = engine.events.recv().await {
            match event {
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::TextDelta(_),
                } if session == draft.id => {
                    engine
                        .commands
                        .send(EngineCommand::CancelTurn { session: draft.id })
                        .unwrap();
                }
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::TurnEnded(hl_core::StopReason::Cancelled),
                } if session == draft.id => {
                    saw_cancelled = true;
                }
                EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::Idle,
                } if session == draft.id && saw_cancelled => break,
                _ => {}
            }
        }
        assert!(saw_cancelled);
    }

    #[tokio::test]
    async fn switching_account_to_devin_alt_passes_api_key_and_runs_in_app() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let alt_dir = data.path().join("accounts").join("devin-alt");
        std::fs::create_dir_all(&alt_dir).unwrap();
        std::fs::write(
            alt_dir.join("credentials.toml"),
            "windsurf_api_key = \"alt-secret-key\"\napi_server_url = \"https://server.codeium.com\"\n",
        )
        .unwrap();

        let (sent_key, mut keys) = mpsc::unbounded_channel();
        let connector = mock_connector(Vec::new(), move |spec, mut peer| {
            let env = &spec.command.as_ref().unwrap().env;
            let key = env.iter().find(|(key, _)| key == "WINDSURF_API_KEY");
            sent_key.send(key.map(|(_, value)| value.clone())).unwrap();
            async move {
                let init = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": init["id"],
                    "result": { "protocolVersion": 1 }
                }))
                .await;
                let created = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": created["id"],
                    "result": { "sessionId": "devin-alt-9" }
                }))
                .await;
                let prompt = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "devin-alt-9",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "hello from alt" }
                        }
                    }
                }))
                .await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": prompt["id"],
                    "result": { "stopReason": "end_turn" }
                }))
                .await;
            }
        });

        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected snapshot");
        };
        let project = snapshot.workspace.unwrap();
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project,
            })
            .unwrap();
        let draft = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::SwitchAccount {
                session: draft.id,
                account: AccountSlot::DevinAlt.id(),
            })
            .unwrap();
        let switched = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        assert_eq!(switched.account, AccountSlot::DevinAlt.id());
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: draft.id,
                text: "hi alt".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let mut reply = String::new();
        while let Some(event) = engine.events.recv().await {
            match event {
                EngineEvent::Launch(_) => panic!("Devin Alt prompt must not emit Launch"),
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::TextDelta(text),
                } if session == draft.id => reply.push_str(&text),
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
                } if session == draft.id => break,
                _ => {}
            }
        }
        assert_eq!(reply, "hello from alt");
        let keys: Vec<Option<String>> = std::iter::from_fn(|| keys.try_recv().ok()).collect();
        assert_eq!(
            keys.last().cloned().flatten().as_deref(),
            Some("alt-secret-key")
        );
    }

    #[tokio::test]
    async fn adding_claude_api_key_and_browser_accounts_isolates_profiles_and_supports_removal() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let (connector, mut spawned) = recording_connector();
        let mut engine = spawn_with(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: Some(workspace.path().to_owned()),
                scan_history: true,
                startup_usage: true,
                startup_spend: true,
            },
            connector,
        );
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected snapshot");
        };
        let project = snapshot.workspace.unwrap();

        engine
            .commands
            .send(EngineCommand::AddAccount {
                provider: ProviderId::Claude,
                label: "API".into(),
                method: LoginMethod::Token,
                value: Some("sk-ant-test-key".into()),
            })
            .unwrap();
        let added = loop {
            if let Some(EngineEvent::AccountUpserted(account)) = engine.events.recv().await
                && account.provider == ProviderId::Claude
                && account.label == "API"
                && matches!(account.profile, hl_core::Profile::ApiKey { .. })
            {
                break account;
            }
        };
        assert!(added.removable);

        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: added.id,
                project,
            })
            .unwrap();
        let session = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await
                && meta.account == added.id
            {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: session.id,
                text: "hello api".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let (_, _, command) = runs_in_app(&mut engine, &mut spawned, session.id).await;
        assert!(command.env.iter().any(|(k, _)| k == "CLAUDE_CONFIG_DIR"));
        assert!(
            command
                .env
                .iter()
                .any(|(k, v)| k == "ANTHROPIC_API_KEY" && v == "sk-ant-test-key")
        );

        engine
            .commands
            .send(EngineCommand::AddAccount {
                provider: ProviderId::Claude,
                label: "Work".into(),
                method: LoginMethod::Browser,
                value: None,
            })
            .unwrap();
        let browser_launch = loop {
            if let Some(EngineEvent::Launch(launch)) = engine.events.recv().await {
                break launch;
            }
        };
        assert_eq!(browser_launch.program, "claude");
        assert_eq!(browser_launch.args, ["auth", "login", "--claudeai"]);
        assert!(
            browser_launch
                .env
                .iter()
                .any(|(k, _)| k == "CLAUDE_CONFIG_DIR")
        );
        assert!(
            browser_launch
                .env_remove
                .iter()
                .any(|k| k == "ANTHROPIC_API_KEY")
        );

        engine
            .commands
            .send(EngineCommand::RemoveAccount { account: added.id })
            .unwrap();
        let removed = loop {
            if let Some(EngineEvent::AccountRemoved(id)) = engine.events.recv().await {
                break id;
            }
        };
        assert_eq!(removed, added.id);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_state_writes_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.toml");
        let link = dir.path().join("linked.toml");
        std::fs::write(&target, "old").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_atomic(&link, "new").unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_state_writes_fall_back_when_the_directory_is_read_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.toml");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = write_atomic(&target, "new");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn oversized_project_prompts_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let commands = dir.path().join(".hyperlattice/commands");
        std::fs::create_dir_all(&commands).unwrap();
        std::fs::write(commands.join("small.md"), "small prompt").unwrap();
        std::fs::write(
            commands.join("big.md"),
            vec![b'x'; MAX_PROJECT_CONFIG_BYTES as usize + 8],
        )
        .unwrap();
        let prompts = prompt_commands(dir.path());
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].name, "small");
    }

    #[test]
    fn oversized_project_mcp_configs_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = br#"{"mcpServers":{"big":{"command":"big"}}}"#.to_vec();
        config.resize(MAX_PROJECT_CONFIG_BYTES as usize + 8, b' ');
        std::fs::write(dir.path().join(".mcp.json"), config).unwrap();
        assert!(read_mcp_servers(ProviderId::Claude, Some(dir.path()), None).is_empty());
    }

    #[test]
    fn codex_mcp_servers_use_the_account_config_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            r#"[mcp_servers.isolated]
command = "isolated-command"
"#,
        )
        .unwrap();
        let servers = read_mcp_servers(ProviderId::Codex, None, Some(dir.path()));
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "isolated");
        assert_eq!(servers[0].transport, "stdio");
        assert_eq!(servers[0].state, McpState::Unverified);
    }

    #[test]
    fn claude_mcp_servers_use_custom_profile_config_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".claude.json"),
            r#"{"mcpServers":{"profile":{"command":"profile-command"}}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{"mcpServers":{"settings":{"url":"https://example.com/mcp"}}}"#,
        )
        .unwrap();
        let servers = read_mcp_servers(ProviderId::Claude, None, Some(dir.path()));
        assert_eq!(servers.len(), 2);
        assert!(servers.iter().any(|server| server.name == "profile"));
        assert!(
            servers
                .iter()
                .any(|server| server.name == "settings" && server.transport == "http")
        );
    }

    #[test]
    fn adopted_claude_profiles_keep_reading_the_legacy_user_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(
            dir.path().join(".claude.json"),
            r#"{"mcpServers":{"legacy":{"command":"legacy-command"}}}"#,
        )
        .unwrap();
        let servers = read_mcp_servers(ProviderId::Claude, None, Some(&config));
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].name, "legacy");
    }

    #[test]
    fn cursor_mcp_servers_read_project_and_user_cursor_configs() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("repo");
        let user_cursor = dir.path().join("home-cursor");
        std::fs::create_dir_all(project.join(".cursor")).unwrap();
        std::fs::create_dir_all(&user_cursor).unwrap();
        std::fs::write(
            project.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"proj-mcp":{"command":"node","args":["server.js"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            user_cursor.join("mcp.json"),
            r#"{"mcpServers":{"user-mcp":{"url":"https://mcp.example.com"}}}"#,
        )
        .unwrap();
        let servers = read_mcp_servers(ProviderId::Cursor, Some(&project), Some(&user_cursor));
        assert_eq!(servers.len(), 2);
        assert!(
            servers
                .iter()
                .any(|server| server.name == "proj-mcp" && server.transport == "stdio")
        );
        assert!(
            servers
                .iter()
                .any(|server| server.name == "user-mcp" && server.transport == "http")
        );
    }

    #[tokio::test]
    async fn cursor_agent_command_and_native_launch_handle_adopted_and_api_key_profiles() {
        let data = tempfile::tempdir().unwrap();
        let adopted_profiles = Profiles::load(data.path().to_owned(), true);
        let cmd = agent_command(
            &adopted_profiles,
            AccountSlot::CursorMain.id(),
            ProviderId::Cursor,
        )
        .unwrap();
        assert_eq!(
            cmd.programs,
            vec![
                ("cursor-agent".to_owned(), vec!["acp".to_owned()]),
                ("agent".to_owned(), vec!["acp".to_owned()]),
            ]
        );
        assert!(cmd.env.is_empty());

        let mut isolated_profiles = Profiles::load(data.path().to_owned(), false);
        let custom = isolated_profiles
            .add(ProviderId::Cursor, "Work".into(), None)
            .unwrap();
        assert!(agent_command(&isolated_profiles, custom.id, ProviderId::Cursor).is_err());

        accounts::save_token(&isolated_profiles, custom.id, "key_cursor_secret")
            .await
            .unwrap();
        let cmd = agent_command(&isolated_profiles, custom.id, ProviderId::Cursor).unwrap();
        assert!(
            cmd.env
                .iter()
                .any(|(k, v)| k == "CURSOR_API_KEY" && v == "key_cursor_secret")
        );
        assert!(cmd.env_remove.iter().any(|k| k == "CURSOR_AUTH_TOKEN"));

        let launch = native_session(
            &isolated_profiles,
            custom.id,
            Some("chat-42"),
            Some("explain"),
        )
        .unwrap();
        assert!(matches!(launch.program.as_str(), "cursor-agent" | "agent"));
        assert_eq!(launch.args, vec!["--resume=chat-42", "explain"]);
        assert!(
            launch
                .env
                .iter()
                .any(|(k, v)| k == "CURSOR_API_KEY" && v == "key_cursor_secret")
        );

        let (browser_login, _) = native_login(&isolated_profiles, custom.id, false).unwrap();
        assert_eq!(browser_login.args, vec!["login"]);
        assert!(browser_login.env.is_empty());

        let (terminal_login, _) = native_login(&isolated_profiles, custom.id, true).unwrap();
        assert_eq!(terminal_login.args, vec!["login"]);
        assert!(
            terminal_login
                .env
                .iter()
                .any(|(k, v)| k == "NO_OPEN_BROWSER" && v == "1")
        );
    }

    #[tokio::test]
    async fn create_worktree_session_materializes_a_clean_git_worktree() {
        let (_data, mut live, _events, _notices) = test_live(pending_connector());
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("file.txt"), "contents\n").unwrap();
        git(&["add", "file.txt"]);
        git(&["commit", "-qm", "initial"]);

        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: repository.path().to_owned(),
                name: "repository".into(),
            },
        );
        live.handle(EngineCommand::CreateWorktreeSession {
            account: AccountSlot::CodexMain.id(),
            project,
            branch: Some("feature/test".into()),
        });
        crate::worktree::drain_cache_tasks();

        let worktree = repository.path().join(".worktrees/feature-test");
        assert_eq!(
            std::fs::read_to_string(worktree.join("file.txt")).unwrap(),
            "contents\n"
        );
        assert!(worktree.join(".git").is_file());
        let status = crate::process::git_command()
            .current_dir(&worktree)
            .args(["status", "--short"])
            .output()
            .unwrap();
        assert!(status.status.success());
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
        let entry = live
            .sessions
            .values()
            .find(|entry| entry.meta.project == project)
            .expect("the worktree session was created");
        assert!(entry.meta.worktree);
        assert_eq!(entry.meta.cwd, worktree);
        assert_eq!(entry.meta.branch.as_deref(), Some("feature/test"));
    }

    #[test]
    fn worktree_setup_script_reads_hyperlattice_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".hyperlattice.toml"),
            r#"
[scripts.setup]
command = "echo ready> setup-ran"
run_on_worktree_create = true
async = false
timeout_secs = 7
"#,
        )
        .unwrap();
        let script = find_worktree_setup_script(dir.path()).unwrap().unwrap();
        assert_eq!(script.name, "setup");
        assert_eq!(script.command, "echo ready> setup-ran");
        assert!(!script.concurrent);
        assert_eq!(script.timeout, Some(Duration::from_secs(7)));

        std::fs::write(
            dir.path().join(".hyperlattice.toml"),
            r#"
[scripts.setup]
command = "echo ready> setup-ran"
runOnWorktreeCreate = true
"#,
        )
        .unwrap();
        let script = find_worktree_setup_script(dir.path()).unwrap().unwrap();
        assert!(script.concurrent);
    }

    #[test]
    fn worktree_setup_script_falls_back_to_the_enclosing_git_root() {
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        let nested = repository.path().join("crates/engine");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "echo ready> setup-ran"
run_on_worktree_create = true
"#,
        )
        .unwrap();

        let script = find_worktree_setup_script(&nested).unwrap().unwrap();
        assert_eq!(script.project_root, repository.path());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_setup_timeout_kills_its_process_group() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("setup.sh"),
            "trap '' TERM\nsh -c 'trap \"\" TERM; echo $$ > child.pid; exec sleep 30' &\nwait\n",
        )
        .unwrap();
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let result = run_worktree_setup_script(
            WorktreeSetupScript {
                name: "setup".into(),
                command: "sh setup.sh".into(),
                concurrent: false,
                timeout: Some(Duration::from_secs(1)),
                project_root: dir.path().to_owned(),
            },
            dir.path().to_owned(),
            dir.path().join("setup.log"),
            cancelled,
        )
        .await;
        assert!(
            result
                .as_ref()
                .is_err_and(|error| error.contains("timed out")),
            "{result:?}"
        );
        let child: u32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(child > 0);
        for _ in 0..20 {
            if !crate::orchestrator::pid_alive(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed-out setup child process survived");
    }

    #[test]
    fn worktree_setup_requires_exact_local_trust() {
        let repository = tempfile::tempdir().unwrap();
        let output = crate::process::git_command()
            .current_dir(repository.path())
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success());
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "echo ready> setup-ran"
run_on_worktree_create = true
"#,
        )
        .unwrap();

        assert!(matches!(
            worktree_setup_script(repository.path()),
            Ok(Some(WorktreeSetupSelection::Untrusted { .. }))
        ));
        let key = trust_worktree_setup(repository.path()).unwrap().unwrap();
        assert_eq!(key.len(), 64);
        assert!(matches!(
            worktree_setup_script(repository.path()),
            Ok(Some(WorktreeSetupSelection::Trusted(_)))
        ));

        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "echo changed> setup-ran"
run_on_worktree_create = true
"#,
        )
        .unwrap();
        assert!(matches!(
            worktree_setup_script(repository.path()),
            Ok(Some(WorktreeSetupSelection::Untrusted { .. }))
        ));
    }

    #[test]
    fn worktree_setup_trust_is_stable_for_uncanonical_project_paths() {
        let repository = tempfile::tempdir().unwrap();
        let output = crate::process::git_command()
            .current_dir(repository.path())
            .args(["init", "-q"])
            .output()
            .unwrap();
        assert!(output.status.success());
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "echo ready> setup-ran"
run_on_worktree_create = true
"#,
        )
        .unwrap();
        let nested = repository.path().join("nested");
        std::fs::create_dir(&nested).unwrap();

        trust_worktree_setup(&nested.join("..")).unwrap();
        assert!(matches!(
            worktree_setup_script(repository.path()),
            Ok(Some(WorktreeSetupSelection::Trusted(_)))
        ));
    }

    #[test]
    fn untrusted_worktree_setup_is_rejected_before_checkout_creation() {
        let (_data, mut live, _events, _notices) = test_live(pending_connector());
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            "[scripts.setup]\ncommand = \"echo ready> setup-ran\"\nrun_on_worktree_create = true\nasync = false\n",
        )
        .unwrap();
        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: repository.path().to_owned(),
                name: "repository".into(),
            },
        );

        live.handle(EngineCommand::CreateWorktreeSession {
            account: AccountSlot::CodexMain.id(),
            project,
            branch: Some("feature/untrusted".into()),
        });

        assert!(live.sessions.is_empty());
        assert!(
            !repository
                .path()
                .join(".worktrees/feature-untrusted")
                .exists()
        );
        let branches = crate::process::git_command()
            .current_dir(repository.path())
            .args(["branch", "--list", "feature/untrusted"])
            .output()
            .unwrap();
        assert!(branches.status.success());
        assert!(branches.stdout.is_empty());
    }

    #[tokio::test]
    async fn shutdown_drain_accepts_worktree_setup_cancellation() {
        let data = tempfile::tempdir().unwrap();
        let (mut engine, mut shutdown) = spawn_inner(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: None,
                scan_history: false,
                startup_usage: false,
                startup_spend: false,
            },
            pending_connector(),
            true,
        );
        while !matches!(engine.events.recv().await, Some(EngineEvent::Snapshot(_))) {}

        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "sleep 30; echo ready> setup-ran"
run_on_worktree_create = true
"#,
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = crate::history::project_id(repository.path());
        engine
            .commands
            .send(EngineCommand::AddProject {
                root: repository.path().to_owned(),
            })
            .unwrap();
        engine
            .commands
            .send(EngineCommand::CreateWorktreeSession {
                account: AccountSlot::CodexMain.id(),
                project,
                branch: Some("feature/cancel-drain".into()),
            })
            .unwrap();
        let session = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                    break meta.id;
                }
            }
        })
        .await
        .expect("worktree session was not created");
        crate::worktree::drain_cache_tasks();

        engine.commands.send(EngineCommand::Shutdown).unwrap();
        engine
            .commands
            .send(EngineCommand::CancelWorktreeSetup { session })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(4), shutdown.recv())
            .await
            .expect("cancelled setup did not finish shutdown");
        assert!(
            !repository
                .path()
                .join(".worktrees/feature-cancel-drain/setup-ran")
                .exists()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_worktree_setup_kills_its_process_group() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("setup.sh"),
            "trap '' TERM\nsh -c 'trap \"\" TERM; echo $$ > child.pid; exec sleep 30' &\nwait\n",
        )
        .unwrap();
        let (cancel, cancelled) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_worktree_setup_script(
            WorktreeSetupScript {
                name: "setup".into(),
                command: "sh setup.sh".into(),
                concurrent: false,
                timeout: None,
                project_root: dir.path().to_owned(),
            },
            dir.path().to_owned(),
            dir.path().join("setup.log"),
            cancelled,
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !std::fs::read_to_string(dir.path().join("child.pid"))
                .is_ok_and(|text| text.trim().parse::<u32>().is_ok())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("setup child did not start");
        cancel.send(true).unwrap();
        let result = tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .expect("cancellation timed out")
            .unwrap();
        assert!(matches!(result, Err(ref error) if error == "cancelled"));
        let child: u32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(child > 0);
        for _ in 0..20 {
            if !crate::orchestrator::pid_alive(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("cancelled setup child process survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn aborting_worktree_setup_kills_its_process_group() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("setup.sh"),
            "sh -c 'echo $$ > child.pid; exec sleep 30' &\nwait\n",
        )
        .unwrap();
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(run_worktree_setup_script(
            WorktreeSetupScript {
                name: "setup".into(),
                command: "sh setup.sh".into(),
                concurrent: false,
                timeout: None,
                project_root: dir.path().to_owned(),
            },
            dir.path().to_owned(),
            dir.path().join("setup.log"),
            cancelled,
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !std::fs::read_to_string(dir.path().join("child.pid"))
                .is_ok_and(|text| text.trim().parse::<u32>().is_ok())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("setup child did not start");
        task.abort();
        let _ = task.await;
        let child: u32 = std::fs::read_to_string(dir.path().join("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(child > 0);
        for _ in 0..20 {
            if !crate::orchestrator::pid_alive(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("aborted setup child process survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_setup_log_is_private_and_capped() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let (_cancel, cancelled) = tokio::sync::watch::channel(false);
        let result = run_worktree_setup_script(
            WorktreeSetupScript {
                name: "setup".into(),
                command: "head -c 1100000 /dev/zero | tr '\\0' x".into(),
                concurrent: false,
                timeout: Some(Duration::from_secs(5)),
                project_root: dir.path().to_owned(),
            },
            dir.path().to_owned(),
            dir.path().join("logs/setup.log"),
            cancelled,
        )
        .await;
        assert_eq!(result, Ok(()));
        let log = dir.path().join("logs/setup.log");
        let metadata = std::fs::metadata(&log).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::metadata(log.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(metadata.len() < MAX_WORKTREE_SETUP_LOG_BYTES as u64 + 128);
        assert!(
            std::fs::read_to_string(log)
                .unwrap()
                .contains("[setup output truncated]")
        );
    }

    #[tokio::test]
    async fn blocking_worktree_setup_finishes_before_queued_prompts_start() {
        let (_data, mut live, _events, _notices) = test_live(pending_connector());
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            "[scripts.setup]\ncommand = \"echo ready> setup-ran\"\nrun_on_worktree_create = true\nasync = false\n",
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: repository.path().to_owned(),
                name: "repository".into(),
            },
        );
        live.handle(EngineCommand::CreateWorktreeSession {
            account: AccountSlot::CodexMain.id(),
            project,
            branch: Some("feature/setup".into()),
        });
        crate::worktree::drain_cache_tasks();
        let session = live
            .sessions
            .values()
            .find(|entry| entry.meta.project == project)
            .map(|entry| entry.meta.id)
            .expect("the worktree session was created");
        assert!(!live.agents.contains_key(&session));
        assert!(live.worktree_setup_blocks_turns(session));

        live.handle(EngineCommand::Prompt {
            session,
            text: "implement it".into(),
            attachments: Vec::new(),
        });
        assert_eq!(live.turn_queues[&session].len(), 1);
        assert!(!live.agents.contains_key(&session));

        let job = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let job = live
                    .tasks
                    .join_next()
                    .await
                    .expect("setup task missing")
                    .expect("setup task panicked");
                if matches!(job, Job::WorktreeSetup { .. }) {
                    break job;
                }
                live.complete(job);
            }
        })
        .await
        .expect("setup timed out");
        live.complete(job);

        let worktree = repository.path().join(".worktrees/feature-setup");
        assert_eq!(
            std::fs::read_to_string(worktree.join("setup-ran"))
                .unwrap()
                .trim(),
            "ready"
        );
        assert!(live.agents.contains_key(&session));
        assert!(!live.turn_queues.contains_key(&session));
        assert!(live.active_turns.contains(&session));
        assert!(!live.worktree_setups.contains_key(&session));
    }

    #[tokio::test]
    async fn failing_blocking_worktree_setup_cancels_queued_prompts_for_restore() {
        let (_data, mut live, mut events, _notices) = test_live(pending_connector());
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "exit 42"
run_on_worktree_create = true
async = false
"#,
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: repository.path().to_owned(),
                name: "repository".into(),
            },
        );
        live.handle(EngineCommand::CreateWorktreeSession {
            account: AccountSlot::CodexMain.id(),
            project,
            branch: Some("feature/failing-setup".into()),
        });
        crate::worktree::drain_cache_tasks();
        let session = live
            .sessions
            .values()
            .find(|entry| entry.meta.project == project)
            .map(|entry| entry.meta.id)
            .expect("the worktree session was created");
        live.handle(EngineCommand::Prompt {
            session,
            text: "restore me".into(),
            attachments: Vec::new(),
        });
        let job = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let job = live
                    .tasks
                    .join_next()
                    .await
                    .expect("setup task missing")
                    .expect("setup task panicked");
                if matches!(job, Job::WorktreeSetup { .. }) {
                    break job;
                }
                live.complete(job);
            }
        })
        .await
        .expect("failing setup timed out");
        live.complete(job);

        assert!(!live.agents.contains_key(&session));
        assert!(!live.turn_queues.contains_key(&session));
        let mut restored = false;
        while let Ok(event) = events.try_recv() {
            if matches!(
                event,
                EngineEvent::TurnQueueCancelled { session: id, entries }
                    if id == session
                        && entries.iter().any(|entry| entry.text.as_ref() == "restore me")
            ) {
                restored = true;
            }
        }
        assert!(restored, "queued prompt was not emitted for restoration");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn clearing_session_cancels_blocking_setup_before_new_turns() {
        let (_data, mut live, _events, _notices) = test_live(pending_connector());
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "sh -c 'echo $$ > child.pid; exec sleep 30' & wait"
run_on_worktree_create = true
async = false
"#,
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: repository.path().to_owned(),
                name: "repository".into(),
            },
        );
        live.handle(EngineCommand::CreateWorktreeSession {
            account: AccountSlot::CodexMain.id(),
            project,
            branch: Some("feature/clear-setup".into()),
        });
        crate::worktree::drain_cache_tasks();
        let session = live
            .sessions
            .values()
            .find(|entry| entry.meta.project == project)
            .map(|entry| entry.meta.id)
            .expect("the worktree session was created");
        let pid_file = repository
            .path()
            .join(".worktrees/feature-clear-setup/child.pid");
        tokio::time::timeout(Duration::from_secs(2), async {
            while !std::fs::read_to_string(&pid_file)
                .is_ok_and(|text| text.trim().parse::<u32>().is_ok())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("setup child did not start");

        live.handle(EngineCommand::ClearSession { session });
        assert!(live.worktree_setup_blocks_turns(session));
        live.handle(EngineCommand::Prompt {
            session,
            text: "continue".into(),
            attachments: Vec::new(),
        });
        assert_eq!(live.turn_queues[&session].len(), 1);
        assert!(!live.agents.contains_key(&session));

        let job = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let job = live
                    .tasks
                    .join_next()
                    .await
                    .expect("setup task missing")
                    .expect("setup task panicked");
                if matches!(job, Job::WorktreeSetup { .. }) {
                    break job;
                }
                live.complete(job);
            }
        })
        .await
        .expect("cancelled setup timed out");
        live.complete(job);
        assert!(!live.worktree_setups.contains_key(&session));
        assert!(live.active_turns.contains(&session));

        let child: u32 = std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(child > 0);
        for _ in 0..20 {
            if !crate::orchestrator::pid_alive(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("cleared setup child process survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn deleting_session_cancels_setup_and_removes_its_log() {
        let (data, mut live, _events, _notices) = test_live(pending_connector());
        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "sh -c 'echo $$ > child.pid; exec sleep 30' & wait"
run_on_worktree_create = true
async = false
"#,
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = ProjectId::random();
        live.projects.insert(
            project,
            Project {
                id: project,
                root: repository.path().to_owned(),
                name: "repository".into(),
            },
        );
        live.handle(EngineCommand::CreateWorktreeSession {
            account: AccountSlot::CodexMain.id(),
            project,
            branch: Some("feature/delete-setup".into()),
        });
        crate::worktree::drain_cache_tasks();
        let session = live
            .sessions
            .values()
            .find(|entry| entry.meta.project == project)
            .map(|entry| entry.meta.id)
            .expect("the worktree session was created");
        let pid_file = repository
            .path()
            .join(".worktrees/feature-delete-setup/child.pid");
        tokio::time::timeout(Duration::from_secs(2), async {
            while !std::fs::read_to_string(&pid_file)
                .is_ok_and(|text| text.trim().parse::<u32>().is_ok())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("setup child did not start");
        let log = data
            .path()
            .join("worktree-setup")
            .join(format!("{session}.log"));
        assert!(log.exists());

        live.handle(EngineCommand::DeleteSession { session });
        assert!(!log.exists());
        let job = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let job = live
                    .tasks
                    .join_next()
                    .await
                    .expect("setup task missing")
                    .expect("setup task panicked");
                if matches!(job, Job::WorktreeSetup { .. }) {
                    break job;
                }
                live.complete(job);
            }
        })
        .await
        .expect("deleted setup timed out");
        live.complete(job);

        let child: u32 = std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(child > 0);
        for _ in 0..20 {
            if !crate::orchestrator::pid_alive(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("deleted setup child process survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interactive_shutdown_cancels_worktree_setup_process_tree() {
        let data = tempfile::tempdir().unwrap();
        let (mut engine, mut shutdown) = spawn_inner(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: None,
                scan_history: false,
                startup_usage: false,
                startup_spend: false,
            },
            pending_connector(),
            false,
        );
        while !matches!(engine.events.recv().await, Some(EngineEvent::Snapshot(_))) {}

        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "sh -c 'echo $$ > child.pid; exec sleep 30' & wait"
run_on_worktree_create = true
"#,
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = crate::history::project_id(repository.path());
        engine
            .commands
            .send(EngineCommand::AddProject {
                root: repository.path().to_owned(),
            })
            .unwrap();
        engine
            .commands
            .send(EngineCommand::CreateWorktreeSession {
                account: AccountSlot::CodexMain.id(),
                project,
                branch: Some("feature/shutdown-setup".into()),
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if matches!(
                    engine.events.recv().await,
                    Some(EngineEvent::SessionUpserted(_))
                ) {
                    break;
                }
            }
        })
        .await
        .expect("worktree session was not created");
        crate::worktree::drain_cache_tasks();
        let pid_file = repository
            .path()
            .join(".worktrees/feature-shutdown-setup/child.pid");
        tokio::time::timeout(Duration::from_secs(2), async {
            while !std::fs::read_to_string(&pid_file)
                .is_ok_and(|text| text.trim().parse::<u32>().is_ok())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("setup child did not start");

        engine.commands.send(EngineCommand::Shutdown).unwrap();
        tokio::time::timeout(Duration::from_secs(3), shutdown.recv())
            .await
            .expect("interactive shutdown did not finish");
        let child: u32 = std::fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(child > 0);
        for _ in 0..20 {
            if !crate::orchestrator::pid_alive(child) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("shutdown left a setup child process alive");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn headless_shutdown_waits_for_async_worktree_setup() {
        let data = tempfile::tempdir().unwrap();
        let (mut engine, mut shutdown) = spawn_inner(
            LiveOptions {
                data: data.path().to_owned(),
                adopt: false,
                workspace: None,
                scan_history: false,
                startup_usage: false,
                startup_spend: false,
            },
            pending_connector(),
            true,
        );
        while !matches!(engine.events.recv().await, Some(EngineEvent::Snapshot(_))) {}

        let repository = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| {
            let output = crate::process::git_command()
                .current_dir(repository.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test User"]);
        std::fs::write(repository.path().join("README.md"), "fixture\n").unwrap();
        git(&["add", "README.md"]);
        git(&["commit", "-qm", "initial"]);
        std::fs::write(
            repository.path().join(".hyperlattice.toml"),
            r#"[scripts.setup]
command = "sleep 1; echo ready> setup-ran"
run_on_worktree_create = true
"#,
        )
        .unwrap();
        trust_worktree_setup(repository.path()).unwrap();

        let project = crate::history::project_id(repository.path());
        engine
            .commands
            .send(EngineCommand::AddProject {
                root: repository.path().to_owned(),
            })
            .unwrap();
        engine
            .commands
            .send(EngineCommand::CreateWorktreeSession {
                account: AccountSlot::CodexMain.id(),
                project,
                branch: Some("feature/async-setup".into()),
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if matches!(
                    engine.events.recv().await,
                    Some(EngineEvent::SessionUpserted(_))
                ) {
                    break;
                }
            }
        })
        .await
        .expect("worktree session was not created");
        crate::worktree::drain_cache_tasks();

        engine.commands.send(EngineCommand::Shutdown).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(150), shutdown.recv())
                .await
                .is_err(),
            "headless shutdown finished before asynchronous setup"
        );
        tokio::time::timeout(Duration::from_secs(4), shutdown.recv())
            .await
            .expect("headless shutdown did not wait for asynchronous setup");
        let worktree = repository.path().join(".worktrees/feature-async-setup");
        assert_eq!(
            std::fs::read_to_string(worktree.join("setup-ran"))
                .unwrap()
                .trim(),
            "ready"
        );
    }
    #[test]
    fn compact_handoff_context_bounds_long_unicode_redacts_secrets_and_keeps_signals() {
        let base64_blob = "A".repeat(120);
        let mut events = vec![
            AgentEvent::UserMessage(format!(
                "Original request: fix UTF-8 🚀 日本語 handling with sk-ant-api03-1234567890abcdefghijklmnop and OPENAI_API_KEY=live_key_9876543210abcd\0\x07\ndata:image/png;base64,{base64_blob}"
            )),
            AgentEvent::TextDelta(
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEAtest\n-----END RSA PRIVATE KEY-----\nAuthorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.payload.sig\nUsing ghp_1234567890abcdefghijklmnop"
                    .into(),
            ),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        ];
        for i in 0..40 {
            events.push(AgentEvent::UserMessage(format!(
                "Middle turn {i}: {}",
                "é".repeat(400)
            )));
            events.push(AgentEvent::TextDelta(format!(
                "Middle reply {i}: {}",
                "中".repeat(400)
            )));
            events.push(AgentEvent::TurnEnded(hl_core::StopReason::EndTurn));
        }
        events.extend([
            AgentEvent::Compacted {
                summary: "Decided on atomic writes".into(),
                before_tokens: None,
                after_tokens: None,
            },
            AgentEvent::ToolCall(hl_core::ToolCall {
                id: hl_core::ToolCallId::new("tc-1"),
                kind: hl_core::ToolKind::Edit,
                title: "Edit parser".into(),
                status: ToolStatus::Failed,
                content: vec![ToolContent::Diff(Box::new(hl_core::FileDiff {
                    path: PathBuf::from("crates/engine/src/live.rs"),
                    old_text: None,
                    new_text: "new".into(),
                }))],
            }),
            AgentEvent::Diff(hl_core::FileDiff {
                path: PathBuf::from("crates/engine/src/live.rs"),
                old_text: None,
                new_text: "newer".into(),
            }),
            AgentEvent::ShellOutput {
                command: "cargo test -p hl-engine".into(),
                output: "failed".into(),
                exit_code: Some(101),
                local_only: false,
                verification: false,
            },
            AgentEvent::Error(hl_core::ProviderError {
                message: "rate limited".into(),
                retryable: true,
            }),
            AgentEvent::UserMessage("Recent follow-up with café".into()),
            AgentEvent::TextDelta("Ready to patch the last test.".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        ]);

        let compact = compact_handoff_context(&events).unwrap();
        assert!(compact.chars().count() <= HANDOFF_CONTEXT_CHARS + 128);
        assert!(compact.contains("Original request: fix UTF-8 🚀 日本語 handling"));
        assert!(compact.contains("characters of earlier transcript omitted"));
        assert!(compact.contains("[binary attachment omitted]"));
        assert!(!compact.contains('\0'));
        assert!(!compact.contains('\x07'));
        assert!(!compact.contains("sk-ant-api03-1234567890abcdefghijklmnop"));
        assert!(!compact.contains("live_key_9876543210abcd"));
        assert!(!compact.contains("MIIEowIBAAKCAQEAtest"));
        assert!(!compact.contains("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"));
        assert!(!compact.contains("ghp_1234567890abcdefghijklmnop"));
        assert!(compact.contains("OPENAI_API_KEY=[REDACTED]"));
        assert!(compact.contains("[REDACTED PRIVATE KEY]"));
        assert!(compact.contains("Bearer [REDACTED]"));
        assert!(compact.contains("Compacted context: Decided on atomic writes"));
        assert!(compact.contains("Tool (failed): Edit parser"));
        assert_eq!(
            compact
                .matches("File changed: crates/engine/src/live.rs")
                .count(),
            1
        );
        assert!(compact.contains("Shell: cargo test -p hl-engine (exit 101)"));
        assert!(compact.contains("Error: rate limited"));
        assert!(compact.contains("User: Recent follow-up with café"));
        assert!(compact.contains("Assistant: Ready to patch the last test."));

        let huge_line = vec![AgentEvent::UserMessage("λ".repeat(15_000))];
        let bounded = compact_handoff_context(&huge_line).unwrap();
        assert!(bounded.chars().count() <= MAX_HANDOFF_MESSAGE_CHARS + 128);
        assert!(bounded.contains("characters omitted"));

        let data_with_unicode_boundary = format!("data:{}ééé", "a".repeat(122));
        assert_eq!(
            sanitize_context_text(&data_with_unicode_boundary),
            data_with_unicode_boundary
        );
        let data_space_unicode_boundary = format!("data: {}é tail", "a".repeat(121));
        assert!(
            compact_handoff_context(&[AgentEvent::UserMessage(data_space_unicode_boundary)])
                .unwrap()
                .contains("é tail")
        );

        let data_then_instruction =
            format!("data:image/png;base64,{base64_blob}\nNever touch production");
        assert_eq!(
            sanitize_context_text(&data_then_instruction),
            "[binary attachment omitted]\nNever touch production"
        );

        let wrapped_data_then_instruction = format!(
            "data:image/png;base64,{}\n{}\nABCD==\nKeep this instruction",
            "A".repeat(54),
            "B".repeat(76),
        );
        assert_eq!(
            sanitize_context_text(&wrapped_data_then_instruction),
            "[binary attachment omitted]\nKeep this instruction"
        );

        let quoted_json =
            r#"{"api_key": "raw_secret_val_987654", "OPENAI_API_KEY": "other_secret_123456"}"#;
        let redacted_json = redact_secrets(quoted_json);
        assert!(!redacted_json.contains("raw_secret_val_987654"));
        assert!(!redacted_json.contains("other_secret_123456"));
        assert_eq!(
            redacted_json,
            r#"{"api_key": "[REDACTED]", "OPENAI_API_KEY": "[REDACTED]"}"#
        );
    }

    #[tokio::test]
    async fn switching_non_empty_chat_transfers_bounded_context_once_and_preserves_prompt() {
        let (prompt_tx, mut prompt_rx) = mpsc::unbounded_channel::<String>();
        let connector = mock_connector(Vec::new(), move |_, mut peer| {
            let prompt_tx = prompt_tx.clone();
            async move {
                let init = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": init["id"],
                    "result": { "protocolVersion": 1 }
                }))
                .await;
                let created = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": created["id"],
                    "result": { "sessionId": "claude-native-1" }
                }))
                .await;
                for _ in 0..2 {
                    let request = peer.read().await;
                    assert_eq!(request["method"], "session/prompt");
                    let text = request["params"]["prompt"][0]["text"]
                        .as_str()
                        .unwrap()
                        .to_owned();
                    prompt_tx.send(text).unwrap();
                    peer.send(serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": request["id"],
                        "result": { "stopReason": "end_turn" }
                    }))
                    .await;
                }
            }
        });

        let (_data, mut live, mut events, mut notices) = test_live(connector);
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("rollout.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"Investigate cache invalidation bug using sk-ant-api03-1234567890abcdefghijklmnop\"}]}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"Found stale epoch key in history cache.\"}]}}\n"
            ),
        )
        .unwrap();

        let parent = SessionId::from_u128(9101);
        let project = ProjectId::random();
        live.sessions.insert(
            parent,
            Entry {
                meta: SessionMeta {
                    id: parent,
                    account: AccountSlot::CodexMain.id(),
                    project,
                    title: "Investigate cache invalidation bug".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account: AccountSlot::CodexMain.id(),
                native: Some("codex-native-1".into()),
                source: Some(Source::Codex(transcript)),
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::SwitchAccount {
            session: parent,
            account: AccountSlot::ClaudeMain.id(),
        });

        let mut child_meta = None;
        while let Ok(event) = events.try_recv() {
            if let EngineEvent::SessionUpserted(meta) = event
                && meta.parent == Some(parent)
            {
                child_meta = Some(meta);
            }
        }
        let child = child_meta.expect("child session created").id;
        assert!(live.pending_switch_contexts.contains_key(&child));

        // Send first prompt immediately before the async context load finishes.
        live.handle(EngineCommand::Prompt {
            session: child,
            text: "Please write the regression test".into(),
            attachments: Vec::new(),
        });
        assert!(prompt_rx.try_recv().is_err());

        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }

        let first_provider_prompt = tokio::time::timeout(Duration::from_secs(5), prompt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(first_provider_prompt.contains(
            "This chat was switched from another account or provider in the same workspace."
        ));
        assert!(!first_provider_prompt.contains("another machine"));
        assert!(first_provider_prompt.contains("User: Investigate cache invalidation bug"));
        assert!(
            first_provider_prompt.contains("Assistant: Found stale epoch key in history cache.")
        );
        assert!(!first_provider_prompt.contains("sk-ant-api03-1234567890abcdefghijklmnop"));
        assert!(first_provider_prompt.contains("[REDACTED]"));
        assert!(
            first_provider_prompt
                .ends_with("User's next prompt:\nPlease write the regression test")
        );

        // User-visible echo and title must preserve the user's prompt intact without hidden context.
        let mut user_echoes = Vec::new();
        let mut updated_title = None;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::UserMessage(text),
                } if session == child => user_echoes.push(text),
                EngineEvent::SessionUpserted(meta) if meta.id == child => {
                    updated_title = Some(meta.title);
                }
                _ => {}
            }
        }
        assert_eq!(user_echoes, vec!["Please write the regression test"]);
        assert_eq!(
            updated_title.as_deref(),
            Some("Please write the regression test")
        );
        assert!(!live.resume_contexts.contains_key(&child));

        // Finish turn 1, then send turn 2 and verify one-shot consumption.
        while let Ok(Some(notice)) =
            tokio::time::timeout(Duration::from_secs(5), notices.recv()).await
        {
            let ended =
                matches!(notice, SessionNotice::TurnFinished { session, .. } if session == child);
            live.handle_notice(notice);
            if ended {
                break;
            }
        }
        live.handle(EngineCommand::Prompt {
            session: child,
            text: "Now run cargo clippy".into(),
            attachments: Vec::new(),
        });
        let second_provider_prompt = tokio::time::timeout(Duration::from_secs(5), prompt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second_provider_prompt, "Now run cargo clippy");

        // Replacing the session after consumption must not resurrect the context.
        let replacement = Found {
            account: AccountRef {
                id: AccountSlot::ClaudeMain.id(),
                provider: ProviderId::Claude,
                slug: "claude-main".into(),
            },
            native_id: "claude-native-1".into(),
            title: "Please write the regression test".into(),
            cwd: dir.path().to_owned(),
            updated_at: Utc::now(),
            source: Source::Claude(dir.path().join("claude.jsonl")),
        };
        let replacement_id = replacement.session_id();
        live.resolve(&mut vec![replacement], child, Utc::now());
        assert!(!live.resume_contexts.contains_key(&replacement_id));
    }

    #[tokio::test]
    async fn switching_session_replaced_before_context_load_drains_buffered_prompt() {
        let (prompt_tx, mut prompt_rx) = mpsc::unbounded_channel::<String>();
        let connector = mock_connector(Vec::new(), move |_, mut peer| {
            let prompt_tx = prompt_tx.clone();
            async move {
                let init = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": init["id"],
                    "result": { "protocolVersion": 1 }
                }))
                .await;
                let created = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": created["id"],
                    "result": { "sessionId": "claude-replaced-1" }
                }))
                .await;
                let request = peer.read().await;
                assert_eq!(request["method"], "session/prompt");
                let prompt = request["params"]["prompt"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let _ = prompt_tx.send(prompt);
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "result": { "stopReason": "end_turn" }
                }))
                .await;
            }
        });
        let (_data, mut live, mut events, _notices) = test_live(connector);
        let dir = tempfile::tempdir().unwrap();
        let rollout = dir.path().join("parent-replace.jsonl");
        std::fs::write(
            &rollout,
            concat!(
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"prior parent request\"}]}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"prior parent answer\"}]}}\n"
            ),
        )
        .unwrap();
        let (parent, _) = insert_test_session(&mut live, 9107);
        live.sessions.get_mut(&parent).unwrap().meta.cwd = dir.path().to_owned();
        live.sessions.get_mut(&parent).unwrap().native = Some("codex-parent-replace".into());
        live.sessions.get_mut(&parent).unwrap().source = Some(Source::Codex(rollout));

        live.handle(EngineCommand::SwitchAccount {
            session: parent,
            account: AccountSlot::ClaudeMain.id(),
        });
        let child = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                EngineEvent::SessionUpserted(meta) if meta.id != parent => Some(meta.id),
                _ => None,
            })
            .expect("child session created");
        assert!(live.pending_switch_contexts.contains_key(&child));

        // Buffer a prompt while Job::SwitchAccountContext is still in flight.
        live.handle(EngineCommand::Prompt {
            session: child,
            text: "follow up before context finishes".into(),
            attachments: Vec::new(),
        });

        // Replace the child session before the background context load completes.
        let replacement = Found {
            account: AccountRef {
                id: AccountSlot::ClaudeMain.id(),
                provider: ProviderId::Claude,
                slug: "claude-main".into(),
            },
            native_id: "claude-replaced-1".into(),
            title: "follow up before context finishes".into(),
            cwd: dir.path().to_owned(),
            updated_at: Utc::now(),
            source: Source::Claude(dir.path().join("claude-replaced.jsonl")),
        };
        let replacement_id = replacement.session_id();
        live.resolve(&mut vec![replacement], child, Utc::now());
        assert!(!live.pending_switch_contexts.contains_key(&child));
        assert!(live.pending_switch_contexts.contains_key(&replacement_id));

        // Now complete the in-flight SwitchAccountContext job.
        while let Some(joined) = live.tasks.join_next().await {
            if let Ok(job) = joined {
                live.complete(job);
            }
        }
        assert!(live.pending_switch_contexts.is_empty());

        let delivered = tokio::time::timeout(Duration::from_secs(5), prompt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(delivered.contains("User: prior parent request"));
        assert!(delivered.contains("Assistant: prior parent answer"));
        assert!(delivered.ends_with("User's next prompt:\nfollow up before context finishes"));
    }

    #[tokio::test]
    async fn switching_empty_draft_and_same_account_keep_lightweight_behavior() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (draft, _) = insert_test_session(&mut live, 9102);

        // Same-account switch is a no-op.
        live.handle(EngineCommand::SwitchAccount {
            session: draft,
            account: AccountSlot::CodexMain.id(),
        });
        let mut saw_already_using = false;
        let mut saw_upsert = false;
        while let Ok(event) = events.try_recv() {
            match event {
                EngineEvent::Notice(notice) if notice.text.contains("Already using") => {
                    saw_already_using = true;
                }
                EngineEvent::SessionUpserted(_) => saw_upsert = true,
                _ => {}
            }
        }
        assert!(saw_already_using);
        assert!(!saw_upsert);

        // Empty draft switches in-place without creating a child or loading context.
        live.handle(EngineCommand::SwitchAccount {
            session: draft,
            account: AccountSlot::ClaudeMain.id(),
        });
        assert_eq!(live.sessions.len(), 1);
        assert_eq!(live.sessions[&draft].account, AccountSlot::ClaudeMain.id());
        assert_eq!(live.sessions[&draft].meta.parent, None);
        assert!(live.resume_contexts.is_empty());
        assert!(live.pending_switch_contexts.is_empty());
    }

    #[tokio::test]
    async fn switching_session_with_missing_history_succeeds_without_context() {
        let (prompt_tx, mut prompt_rx) = mpsc::unbounded_channel::<String>();
        let connector = mock_connector(Vec::new(), move |_, mut peer| {
            let prompt_tx = prompt_tx.clone();
            async move {
                let init = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": init["id"],
                    "result": { "protocolVersion": 1 }
                }))
                .await;
                let created = peer.read().await;
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": created["id"],
                    "result": { "sessionId": "claude-missing-1" }
                }))
                .await;
                let request = peer.read().await;
                let text = request["params"]["prompt"][0]["text"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                prompt_tx.send(text).unwrap();
                peer.send(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": request["id"],
                    "result": { "stopReason": "end_turn" }
                }))
                .await;
            }
        });

        let (_data, mut live, mut events, _notices) = test_live(connector);
        let dir = tempfile::tempdir().unwrap();
        let parent = SessionId::from_u128(9103);
        live.sessions.insert(
            parent,
            Entry {
                meta: SessionMeta {
                    id: parent,
                    account: AccountSlot::CodexMain.id(),
                    project: ProjectId::random(),
                    title: "Missing history".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account: AccountSlot::CodexMain.id(),
                native: Some("missing-native".into()),
                source: Some(Source::Codex(dir.path().join("does-not-exist.jsonl"))),
                fork: None,
                history_cutoff: None,
            },
        );

        live.handle(EngineCommand::SwitchAccount {
            session: parent,
            account: AccountSlot::ClaudeMain.id(),
        });
        let child = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                EngineEvent::SessionUpserted(meta) if meta.parent == Some(parent) => Some(meta.id),
                _ => None,
            })
            .unwrap();

        live.handle(EngineCommand::Prompt {
            session: child,
            text: "start fresh".into(),
            attachments: Vec::new(),
        });
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }
        let received = tokio::time::timeout(Duration::from_secs(5), prompt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received, "start fresh");
    }

    #[tokio::test]
    async fn switching_session_with_cutoff_truncates_transferred_context() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("cutoff.jsonl");
        std::fs::write(
            &transcript,
            concat!(
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"turn zero request\"}]}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"turn zero reply\"}]}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"reverted turn one request\"}]}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"reverted turn one reply\"}]}}\n"
            ),
        )
        .unwrap();

        let parent = SessionId::from_u128(9104);
        live.sessions.insert(
            parent,
            Entry {
                meta: SessionMeta {
                    id: parent,
                    account: AccountSlot::CodexMain.id(),
                    project: ProjectId::random(),
                    title: "Cutoff chat".into(),
                    cwd: dir.path().to_owned(),
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
                account: AccountSlot::CodexMain.id(),
                native: Some("cutoff-native".into()),
                source: Some(Source::Codex(transcript)),
                fork: None,
                history_cutoff: Some(1),
            },
        );

        live.handle(EngineCommand::SwitchAccount {
            session: parent,
            account: AccountSlot::ClaudeMain.id(),
        });
        let child = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                EngineEvent::SessionUpserted(meta) if meta.parent == Some(parent) => Some(meta.id),
                _ => None,
            })
            .unwrap();
        while let Some(job) = live.tasks.join_next().await {
            live.complete(job.unwrap());
        }

        let ctx = live
            .resume_contexts
            .get(&child)
            .expect("child context loaded");
        assert_eq!(ctx.origin, ResumeContextOrigin::AccountSwitch);
        assert!(ctx.transcript.contains("turn zero request"));
        assert!(ctx.transcript.contains("turn zero reply"));
        assert!(!ctx.transcript.contains("reverted turn one"));
    }

    #[tokio::test]
    async fn account_switch_context_consumed_by_steer_and_cleared_on_clear_session() {
        let (_data, mut live, _events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        let (session, _) = insert_test_session(&mut live, 9105);
        live.resume_contexts.insert(
            session,
            ResumeContext::account_switch("User: earlier task\nAssistant: done\n".into()),
        );
        live.handle(EngineCommand::SteerTurn {
            session,
            text: "adjust approach".into(),
            attachments: Vec::new(),
        });
        assert!(!live.resume_contexts.contains_key(&session));

        let (cleared, _) = insert_test_session(&mut live, 9106);
        let inbox = live.data.join("handoffs/inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        let transcript = live.data.join("cleared-transcript.jsonl");
        std::fs::write(&transcript, "{\"role\":\"user\",\"text\":\"stale\"}\n").unwrap();
        let worktree = live.data.join("cleared-worktree");
        std::fs::create_dir_all(&worktree).unwrap();
        let record = crate::handoff::HandoffInboxRecord {
            version: 1,
            id: "cleared-handoff".into(),
            received_at: Utc::now(),
            title: "Cleared".into(),
            worktree,
            transcript: transcript.clone(),
            provider: Some("codex".into()),
            native_id: None,
            archived: false,
            deleted: false,
        };
        std::fs::write(
            inbox.join("cleared-handoff.json"),
            serde_json::to_string(&record).unwrap(),
        )
        .unwrap();
        live.handoffs.insert(
            cleared,
            HandoffState {
                id: "cleared-handoff".into(),
                transcript,
                context: Some("stale handoff context".into()),
            },
        );
        live.resume_contexts
            .insert(cleared, ResumeContext::account_switch("User: stale".into()));
        live.pending_switch_contexts
            .insert(cleared, PendingSwitchContext::new(0));
        live.handle(EngineCommand::ClearSession { session: cleared });
        assert!(!live.handoffs.contains_key(&cleared));
        assert!(!live.resume_contexts.contains_key(&cleared));
        assert!(!live.pending_switch_contexts.contains_key(&cleared));
        assert!(
            crate::handoff::read_inbox_records(&inbox)
                .iter()
                .all(|item| item.deleted)
        );
        live.handle(EngineCommand::SwitchAccount {
            session: cleared,
            account: AccountSlot::ClaudeMain.id(),
        });
        assert!(live.resume_contexts.is_empty());
        assert!(live.pending_switch_contexts.is_empty());
        live.handle(EngineCommand::DeleteSession { session: cleared });
        live.import_handoff_inbox();
        assert!(!live.sessions.contains_key(&cleared));
    }

    #[tokio::test]
    async fn import_session_keeps_machine_handoff_wording_distinct_from_account_switch() {
        let (_data, mut live, mut events, _notices) =
            test_live(mock_connector(Vec::new(), |_, _| async move {}));
        live.handle(EngineCommand::ImportSession {
            account: AccountSlot::ClaudeMain.id(),
            project: ProjectId::random(),
            title: "Imported chat".into(),
            cwd: PathBuf::from("/tmp/import-test"),
            events: vec![AgentEvent::UserMessage("from remote host".into())],
            native_id: None,
            resume_context: true,
        });
        let imported = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                EngineEvent::SessionUpserted(meta) => Some(meta.id),
                _ => None,
            })
            .unwrap();
        let ctx = live.resume_contexts.get(&imported).unwrap();
        assert_eq!(ctx.origin, ResumeContextOrigin::MachineHandoff);
        let wrapped = prompt_with_resume_context(ctx, "continue".into());
        assert!(wrapped.contains("This chat was handed off from another machine."));
        assert!(wrapped.ends_with("User's first prompt after handoff:\ncontinue"));
    }

    #[tokio::test]
    async fn switching_continued_handoff_and_very_long_chat_preserves_opening_and_recent_turns() {
        let dir = tempfile::tempdir().unwrap();
        let handoff_transcript = dir.path().join("handoff.jsonl");
        std::fs::write(
            &handoff_transcript,
            concat!(
                "{\"role\":\"user\",\"text\":\"original handoff request\"}\n",
                "{\"role\":\"assistant\",\"text\":\"original handoff reply\"}\n"
            ),
        )
        .unwrap();
        let local_rollout = dir.path().join("continued.jsonl");
        let wrapped_local_prompt = prompt_with_handoff_context(
            "User: original handoff request\nAssistant: original handoff reply\n",
            "new local turn after handoff".into(),
        );
        let wrapped_user_line = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": wrapped_local_prompt}],
            }
        });
        std::fs::write(
            &local_rollout,
            format!(
                "{wrapped_user_line}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"local follow-up reply\"}}]}}}}\n"
            ),
        )
        .unwrap();
        let combined = load_switch_account_context(
            Some(handoff_transcript),
            Some(Source::Codex(local_rollout.clone())),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(combined.matches("original handoff request").count(), 1);
        assert!(!combined.contains(HANDOFF_PROMPT_PREFIX));
        assert!(combined.contains("User: original handoff request"));
        assert!(combined.contains("User: new local turn after handoff"));
        assert!(combined.contains("Assistant: local follow-up reply"));

        // Rewound handoff sessions must honor history_cutoff on handoff_transcript events
        // and must not fall back to an untruncated fallback context.
        let rewound_handoff = dir.path().join("rewound-handoff.jsonl");
        std::fs::write(
            &rewound_handoff,
            concat!(
                "{\"role\":\"user\",\"text\":\"handoff turn zero\"}\n",
                "{\"role\":\"assistant\",\"text\":\"handoff reply zero\"}\n",
                "{\"role\":\"user\",\"text\":\"handoff reverted turn one\"}\n",
                "{\"role\":\"assistant\",\"text\":\"handoff reverted reply one\"}\n"
            ),
        )
        .unwrap();
        let truncated_handoff = load_switch_account_context(
            Some(rewound_handoff.clone()),
            None,
            None,
            None,
            Some(1),
            Some("User: untruncated fallback".into()),
        )
        .unwrap();
        assert!(truncated_handoff.contains("handoff turn zero"));
        assert!(truncated_handoff.contains("handoff reply zero"));
        assert!(!truncated_handoff.contains("handoff reverted turn one"));
        assert!(
            load_switch_account_context(
                Some(rewound_handoff.clone()),
                None,
                None,
                None,
                Some(0),
                Some("User: untruncated fallback".into()),
            )
            .is_none()
        );

        // Rewinding a continued handoff to local turn 0 must keep the imported handoff
        // transcript while dropping local turns at or after the checkpoint.
        let rewound_continued = load_switch_account_context(
            Some(rewound_handoff),
            Some(Source::Codex(local_rollout)),
            None,
            None,
            Some(0),
            None,
        )
        .unwrap();
        assert!(rewound_continued.contains("handoff turn zero"));
        assert!(rewound_continued.contains("handoff reverted turn one"));
        assert!(!rewound_continued.contains("new local turn after handoff"));

        // Chat with > 4000 events must still preserve its opening request in the head.
        let long_rollout = dir.path().join("very-long.jsonl");
        let mut lines = String::new();
        lines.push_str("{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"very first opening request\"}]}}\n");
        for i in 0..2_200 {
            lines.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"turn {i}\"}}]}}}}\n"
            ));
            lines.push_str(&format!(
                "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{{\"type\":\"output_text\",\"text\":\"reply {i}\"}}]}}}}\n"
            ));
        }
        std::fs::write(&long_rollout, lines).unwrap();
        let long_ctx = load_switch_account_context(
            None,
            Some(Source::Codex(long_rollout)),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(long_ctx.contains("User: very first opening request"));
        assert!(long_ctx.contains("Assistant: reply 2199"));
        assert!(long_ctx.chars().count() <= HANDOFF_CONTEXT_CHARS + 128);
    }
}

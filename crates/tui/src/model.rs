use crate::prefs::Prefs;
use crate::transcript::Transcript;
use crate::ui;
use chrono::{DateTime, Utc};
use hashbrown::{HashMap, HashSet};
use hl_core::apply_turn_queue_changes;
use hl_core::{
    Account, AccountId, AgentEvent, Capabilities, EngineEvent, McpServerStatus, NodeId, Project,
    ProjectId, PromptCommand, SessionConfig, SessionGoal, SessionId, SessionMeta, SessionStatus,
    TokenSpend, TokenUsage, UsageState,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

const MAX_TAG_LEN: usize = 24;
pub(crate) const HISTORY_SYNC_CHUNK: u32 = 300;

pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut normalized = String::new();
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !normalized.is_empty() && !prev_dash {
                normalized.push('-');
                prev_dash = true;
            }
            continue;
        }
        for lower in ch.to_lowercase() {
            if lower.is_alphanumeric() || matches!(lower, '-' | '_' | '/' | '.') {
                normalized.push(lower);
                prev_dash = lower == '-';
            }
        }
    }
    while normalized.ends_with('-') {
        normalized.pop();
    }
    if normalized.is_empty() || normalized.chars().count() > MAX_TAG_LEN {
        return None;
    }
    Some(normalized)
}

pub fn format_tags(tags: &[String]) -> String {
    tags.iter()
        .map(|tag| format!("#{tag}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusMark {
    Idle,
    Running,
    Waiting,
    Failed,
    Unread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attention {
    Waiting,
    Failed,
    Unread,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusMap {
    values: HashMap<SessionId, SessionStatus>,
    waiting_or_failed: HashSet<SessionId>,
}

impl StatusMap {
    fn indexed(status: SessionStatus) -> bool {
        matches!(
            status,
            SessionStatus::WaitingPermission | SessionStatus::Failed
        )
    }

    pub fn clear(&mut self) {
        self.values.clear();
        self.waiting_or_failed.clear();
    }

    pub fn insert(&mut self, session: SessionId, status: SessionStatus) -> Option<SessionStatus> {
        if Self::indexed(status) {
            self.waiting_or_failed.insert(session);
        } else {
            self.waiting_or_failed.remove(&session);
        }
        self.values.insert(session, status)
    }

    pub fn remove(&mut self, session: &SessionId) -> Option<SessionStatus> {
        self.waiting_or_failed.remove(session);
        self.values.remove(session)
    }

    pub fn get(&self, session: &SessionId) -> Option<&SessionStatus> {
        self.values.get(session)
    }

    pub fn values(&self) -> impl Iterator<Item = &SessionStatus> {
        self.values.values()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&SessionId, &mut SessionStatus) -> bool) {
        self.values.retain(|session, status| keep(session, status));
        self.waiting_or_failed = self
            .values
            .iter()
            .filter_map(|(session, status)| Self::indexed(*status).then_some(*session))
            .collect();
    }

    pub fn set_all(&mut self, status: SessionStatus) {
        for value in self.values.values_mut() {
            *value = status;
        }
        self.waiting_or_failed = if Self::indexed(status) {
            self.values.keys().copied().collect()
        } else {
            HashSet::new()
        };
    }

    fn attentional(&self) -> impl Iterator<Item = &SessionId> {
        self.waiting_or_failed.iter()
    }

    fn is_attentional(&self, session: &SessionId) -> bool {
        self.waiting_or_failed.contains(session)
    }
}

#[derive(Clone, Debug, PartialEq)]
struct JournaledTextTail {
    text: String,
    offset: usize,
}

fn filter_journaled_text_tail(
    tails: &mut HashMap<(SessionId, bool), JournaledTextTail>,
    session: SessionId,
    event: AgentEvent,
) -> Option<AgentEvent> {
    let Some((thought, fragment)) = text_event_parts(&event) else {
        return Some(event);
    };
    let key = (session, thought);
    let Some(state) = tails.get_mut(&key) else {
        return Some(event);
    };
    let tail = &state.text[state.offset..];
    let common = tail.len().min(fragment.len());
    if tail.as_bytes()[..common] != fragment.as_bytes()[..common] {
        tails.remove(&key);
        return Some(event);
    }
    if fragment.len() <= tail.len() {
        state.offset += fragment.len();
        if state.offset == state.text.len() {
            tails.remove(&key);
        }
        return None;
    }
    let overflow = tail.len();
    tails.remove(&key);
    match event {
        AgentEvent::TextDelta(mut text) => {
            let rest = text.split_off(overflow);
            Some(AgentEvent::TextDelta(rest))
        }
        AgentEvent::ThoughtDelta(mut text) => {
            let rest = text.split_off(overflow);
            Some(AgentEvent::ThoughtDelta(rest))
        }
        other => Some(other),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemoteNode {
    pub node: NodeId,
    pub name: String,
    pub connected: bool,
    pub sessions: Vec<hl_core::NodeSessionSummary>,
    pub capabilities: Option<hl_core::NodeCapabilities>,
    pub load: Option<hl_core::NodeLoad>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub accounts: Vec<Account>,
    pub(crate) projects: Vec<Project>,
    pub(crate) sessions: Vec<SessionMeta>,
    pub status: StatusMap,
    pub turn_queues: HashMap<SessionId, Vec<hl_core::TurnQueueEntry>>,
    pub unread: HashSet<SessionId>,
    pub manual_unread: HashSet<SessionId>,
    pub attention_pending: HashSet<SessionId>,
    pub acknowledged_failures: HashSet<SessionId>,
    pub usage: HashMap<AccountId, UsageState>,
    pub usage_read_at: HashMap<AccountId, DateTime<Utc>>,
    pub capabilities: HashMap<AccountId, Capabilities>,
    pub configs: HashMap<SessionId, SessionConfig>,
    pub goals: HashMap<SessionId, SessionGoal>,
    pub tags: HashMap<SessionId, Vec<String>>,
    pub notes: HashMap<SessionId, String>,
    pub transcripts: HashMap<SessionId, Transcript>,
    pub native_ids: HashMap<SessionId, String>,
    pub resume_sessions: HashMap<SessionId, SessionId>,
    history_cursors: HashMap<SessionId, hl_core::HistoryCursor>,
    history_base_seqs: HashMap<SessionId, u64>,
    pending_history_events: HashMap<SessionId, VecDeque<PendingHistoryEvent>>,
    speculative_history_tails: HashSet<SessionId>,
    forward_syncing: HashSet<SessionId>,
    deferred_history_events: HashMap<SessionId, VecDeque<AgentEvent>>,
    journaled_text_tails: HashMap<(SessionId, bool), JournaledTextTail>,
    pub prompt_commands: HashMap<SessionId, Vec<PromptCommand>>,
    pub prompt_suggestions: HashMap<SessionId, String>,
    pub token_usage: HashMap<SessionId, TokenUsage>,
    pub spend: HashMap<AccountId, TokenSpend>,
    pub mcp: HashMap<AccountId, Vec<McpServerStatus>>,
    pub active: Option<SessionId>,
    recent_sessions: Vec<SessionId>,
    pub workspace: Option<ProjectId>,
    pub local_device_name: String,
    pub remote_node: Option<RemoteNode>,
    pub remote_peers: BTreeMap<NodeId, RemoteNode>,
    pub now: DateTime<Utc>,
    pub(crate) snapshot_loaded: bool,
    session_order_revision: u64,
    account_revision: u64,
    history_prepend: Option<(SessionId, usize)>,
    session_order_cache: SessionOrderCache,
    lookup_cache: LookupCache,
}

#[derive(Clone, Default)]
struct SessionOrderCache(RefCell<Option<Rc<SessionOrder>>>);

impl std::fmt::Debug for SessionOrderCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionOrderCache").finish_non_exhaustive()
    }
}

impl PartialEq for SessionOrderCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Default)]
struct LookupCache(RefCell<Option<Rc<Lookup>>>);

impl std::fmt::Debug for LookupCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LookupCache").finish_non_exhaustive()
    }
}

impl PartialEq for LookupCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
struct Lookup {
    revision: u64,
    sessions: HashMap<SessionId, usize>,
    projects: HashMap<ProjectId, usize>,
}

#[derive(Clone, Debug)]
struct SessionOrder {
    revision: u64,
    projects: Vec<usize>,
    groups: Vec<(usize, Vec<usize>)>,
    project_pos: Vec<usize>,
}

fn history_durable(event: &AgentEvent) -> bool {
    matches!(
        event,
        AgentEvent::UserMessage(_)
            | AgentEvent::TextDelta(_)
            | AgentEvent::ThoughtDelta(_)
            | AgentEvent::ToolCall(_)
            | AgentEvent::ToolUpdate(_)
            | AgentEvent::TurnEnded(_)
    )
}

const TEXT_FINGERPRINT_SEED: u64 = 0x7465_7874_646c_7431;
const THOUGHT_FINGERPRINT_SEED: u64 = 0x7468_6f75_6768_7431;
const TOOL_FINGERPRINT_SEED: u64 = 0x7468_6f6f_6c63_6c31;

#[derive(Clone)]
enum PendingHistoryEvent {
    Other(u64),
    Text {
        thought: bool,
        hasher: xxhash_rust::xxh64::Xxh64,
        open: bool,
    },
}

impl std::fmt::Debug for PendingHistoryEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingHistoryEvent")
            .field("fingerprint", &self.fingerprint())
            .finish_non_exhaustive()
    }
}

impl PartialEq for PendingHistoryEvent {
    fn eq(&self, other: &Self) -> bool {
        self.fingerprint() == other.fingerprint()
    }
}

impl PendingHistoryEvent {
    fn fingerprint(&self) -> u64 {
        match self {
            Self::Other(fingerprint) => *fingerprint,
            Self::Text { hasher, .. } => hasher.digest(),
        }
    }
}

fn pending_text_kind(event: &AgentEvent) -> Option<bool> {
    match event {
        AgentEvent::TextDelta(_) => Some(false),
        AgentEvent::ThoughtDelta(_) => Some(true),
        _ => None,
    }
}

fn text_fingerprint(text: &str, thought: bool) -> xxhash_rust::xxh64::Xxh64 {
    let seed = if thought {
        THOUGHT_FINGERPRINT_SEED
    } else {
        TEXT_FINGERPRINT_SEED
    };
    let mut hasher = xxhash_rust::xxh64::Xxh64::new(seed);
    hasher.update(text.as_bytes());
    hasher
}

fn history_event_fingerprint(event: &AgentEvent) -> u64 {
    match event {
        AgentEvent::TextDelta(text) => text_fingerprint(text, false).digest(),
        AgentEvent::ThoughtDelta(text) => text_fingerprint(text, true).digest(),
        AgentEvent::ToolCall(call) => {
            xxhash_rust::xxh64::xxh64(call.id.0.as_bytes(), TOOL_FINGERPRINT_SEED)
        }
        _ => bincode::serialize(event)
            .map(|bytes| xxhash_rust::xxh3::xxh3_64(&bytes))
            .unwrap_or_default(),
    }
}

fn close_pending_text(pending: &mut VecDeque<PendingHistoryEvent>) {
    if let Some(PendingHistoryEvent::Text { open, .. }) = pending.back_mut() {
        *open = false;
    }
}

fn push_pending_history_event(pending: &mut VecDeque<PendingHistoryEvent>, event: &AgentEvent) {
    if let Some(thought) = pending_text_kind(event) {
        let text = match event {
            AgentEvent::TextDelta(text) | AgentEvent::ThoughtDelta(text) => text,
            _ => unreachable!(),
        };
        if let Some(PendingHistoryEvent::Text {
            thought: open_thought,
            hasher,
            open: true,
        }) = pending.back_mut()
            && *open_thought == thought
        {
            hasher.update(text.as_bytes());
            return;
        }
        if pending.len() < 2048 {
            pending.push_back(PendingHistoryEvent::Text {
                thought,
                hasher: text_fingerprint(text, thought),
                open: true,
            });
        }
    } else if pending.len() < 2048 {
        pending.push_back(PendingHistoryEvent::Other(history_event_fingerprint(event)));
    }
}

fn push_deferred_history_event(deferred: &mut VecDeque<AgentEvent>, event: AgentEvent) {
    match (deferred.back_mut(), event) {
        (Some(AgentEvent::TextDelta(existing)), AgentEvent::TextDelta(text)) => {
            existing.push_str(&text);
        }
        (Some(AgentEvent::ThoughtDelta(existing)), AgentEvent::ThoughtDelta(text)) => {
            existing.push_str(&text);
        }
        (_, event) => deferred.push_back(event),
    }
}

fn text_event_parts(event: &AgentEvent) -> Option<(bool, &str)> {
    match event {
        AgentEvent::TextDelta(text) => Some((false, text)),
        AgentEvent::ThoughtDelta(text) => Some((true, text)),
        _ => None,
    }
}

fn deferred_text_parts(
    deferred: Option<&VecDeque<AgentEvent>>,
    thought: bool,
) -> Option<(usize, &str)> {
    let deferred = deferred?;
    let mut skipped = 0;
    while matches!(deferred.get(skipped), Some(AgentEvent::TextItemStarted)) {
        skipped += 1;
    }
    let (kind, text) = text_event_parts(deferred.get(skipped)?)?;
    (kind == thought).then_some((skipped, text))
}

fn transcript_text_tail(transcript: &Transcript, thought: bool) -> Option<&str> {
    match (thought, transcript.items.last()) {
        (false, Some(crate::transcript::Item::Assistant(text))) => Some(text),
        (true, Some(crate::transcript::Item::Thought(text))) => Some(text),
        _ => None,
    }
}

fn text_parts_start_with(history: &str, visible: &str, deferred: &str) -> bool {
    let visible_take = visible.len().min(history.len());
    if history.as_bytes()[..visible_take] != visible.as_bytes()[..visible_take] {
        return false;
    }
    let deferred_take = history.len() - visible_take;
    deferred_take <= deferred.len()
        && history.as_bytes()[visible_take..] == deferred.as_bytes()[..deferred_take]
}

fn streaming_text_overlap(
    history: &str,
    visible: &str,
    deferred: &str,
    thought: bool,
) -> Option<(usize, u64)> {
    let mut hasher = text_fingerprint(visible, thought);
    hasher.update(deferred.as_bytes());
    let combined = visible.len() + deferred.len();
    if combined <= history.len()
        && history.as_bytes()[..visible.len()] == *visible.as_bytes()
        && history.as_bytes()[visible.len()..combined] == *deferred.as_bytes()
    {
        return Some((combined, hasher.digest()));
    }
    if visible.is_empty() && !deferred.is_empty() {
        let start = history.rfind(deferred)?;
        return Some((start + deferred.len(), hasher.digest()));
    }
    None
}

fn history_text_includes_deferred(history: &AgentEvent, deferred: &AgentEvent) -> bool {
    match (history, deferred) {
        (AgentEvent::TextDelta(history), AgentEvent::TextDelta(deferred))
        | (AgentEvent::ThoughtDelta(history), AgentEvent::ThoughtDelta(deferred)) => {
            !deferred.is_empty() && history.ends_with(deferred)
        }
        _ => false,
    }
}

fn history_text_is_a_deferred_prefix(history: &AgentEvent, deferred: &AgentEvent) -> bool {
    match (history, deferred) {
        (AgentEvent::TextDelta(history), AgentEvent::TextDelta(deferred))
        | (AgentEvent::ThoughtDelta(history), AgentEvent::ThoughtDelta(deferred)) => {
            !history.is_empty() && deferred.starts_with(history)
        }
        _ => false,
    }
}

fn default_env_device_name() -> String {
    for key in ["HYPERLATTICE_NODE_NAME", "COMPUTERNAME", "HOSTNAME"] {
        if let Some(value) = std::env::var_os(key) {
            let trimmed = value.to_string_lossy().trim().to_owned();
            if !trimmed.is_empty() {
                return trimmed;
            }
        }
    }
    "local".into()
}

impl Model {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            accounts: Vec::new(),
            projects: Vec::new(),
            sessions: Vec::new(),
            status: StatusMap::default(),
            turn_queues: HashMap::new(),
            unread: HashSet::new(),
            manual_unread: HashSet::new(),
            attention_pending: HashSet::new(),
            acknowledged_failures: HashSet::new(),
            usage: HashMap::new(),
            usage_read_at: HashMap::new(),
            capabilities: HashMap::new(),
            configs: HashMap::new(),
            goals: HashMap::new(),
            tags: HashMap::new(),
            notes: HashMap::new(),
            transcripts: HashMap::new(),
            native_ids: HashMap::new(),
            resume_sessions: HashMap::new(),
            history_cursors: HashMap::new(),
            history_base_seqs: HashMap::new(),
            pending_history_events: HashMap::new(),
            speculative_history_tails: HashSet::new(),
            forward_syncing: HashSet::new(),
            deferred_history_events: HashMap::new(),
            journaled_text_tails: HashMap::new(),
            prompt_commands: HashMap::new(),
            prompt_suggestions: HashMap::new(),
            token_usage: HashMap::new(),
            spend: HashMap::new(),
            mcp: HashMap::new(),
            active: None,
            recent_sessions: Vec::new(),
            workspace: None,
            local_device_name: default_env_device_name(),
            remote_node: None,
            remote_peers: BTreeMap::new(),
            now,
            snapshot_loaded: false,
            session_order_revision: 0,
            account_revision: 0,
            history_prepend: None,
            session_order_cache: SessionOrderCache::default(),
            lookup_cache: LookupCache::default(),
        }
    }

    fn lookup(&self) -> Rc<Lookup> {
        if let Some(lookup) = self.lookup_cache.0.borrow().as_ref()
            && lookup.revision == self.session_order_revision
        {
            return Rc::clone(lookup);
        }
        let lookup = Rc::new(Lookup {
            revision: self.session_order_revision,
            sessions: self
                .sessions()
                .enumerate()
                .map(|(index, session)| (session.id, index))
                .collect(),
            projects: self
                .projects()
                .enumerate()
                .map(|(index, project)| (project.id, index))
                .collect(),
        });
        *self.lookup_cache.0.borrow_mut() = Some(Rc::clone(&lookup));
        lookup
    }

    pub(crate) fn sidebar_revisions(&self) -> (u64, u64, u64) {
        (
            self.session_order_revision,
            self.account_revision,
            self.sidebar_activity_key(),
        )
    }

    pub fn device_name(&self) -> &str {
        if let Some(remote) = &self.remote_node
            && !remote.name.trim().is_empty()
        {
            return remote.name.trim();
        }
        let local = self.local_device_name.trim();
        if local.is_empty() { "local" } else { local }
    }

    pub fn is_working_thread(&self, session: SessionId) -> bool {
        matches!(
            self.status_of(session),
            SessionStatus::Running | SessionStatus::WaitingPermission
        ) || self.attention_pending.contains(&session)
    }

    pub fn is_active_thread(&self, session: SessionId) -> bool {
        self.active == Some(session)
            || self.status_of(session) != SessionStatus::Idle
            || self.unread.contains(&session)
            || self.attention_pending.contains(&session)
    }

    fn sidebar_activity_key(&self) -> u64 {
        fn mix(mut x: u64) -> u64 {
            x ^= x >> 33;
            x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
            x ^= x >> 33;
            x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
            x ^ (x >> 33)
        }
        fn session_hash(id: SessionId, salt: u64) -> u64 {
            let raw = id.0.as_u128();
            mix((raw as u64) ^ ((raw >> 64) as u64).rotate_left(17) ^ salt)
        }
        let mut acc = self
            .active
            .map_or(0, |id| session_hash(id, 0x1111_2222_3333_4444));
        for (&id, &status) in &self.status.values {
            if status != SessionStatus::Idle {
                let tag = match status {
                    SessionStatus::Idle => 0,
                    SessionStatus::Running => 1,
                    SessionStatus::WaitingPermission => 2,
                    SessionStatus::Failed => 3,
                };
                acc = acc.wrapping_add(session_hash(id, 0x5555_0000 ^ tag));
            }
        }
        for &id in &self.unread {
            acc = acc.wrapping_add(session_hash(id, 0x7777_8888_9999_aaaa));
        }
        for &id in &self.attention_pending {
            acc = acc.wrapping_add(session_hash(id, 0xbbbb_cccc_dddd_eeee));
        }
        acc
    }

    pub(crate) fn session_order_revision(&self) -> u64 {
        self.session_order_revision
    }

    pub fn take_history_prepend(&mut self) -> Option<(SessionId, usize)> {
        self.history_prepend.take()
    }

    pub fn apply(&mut self, event: EngineEvent) {
        self.history_prepend = None;
        match event {
            EngineEvent::Snapshot(snapshot) => {
                self.accounts = snapshot.accounts;
                self.projects = snapshot.projects;
                self.sessions = snapshot.sessions;
                self.usage = snapshot.usage.into_iter().collect();
                self.usage_read_at = self
                    .usage
                    .iter()
                    .filter_map(|(&account, state)| {
                        matches!(state, UsageState::Fresh(_)).then_some((account, self.now))
                    })
                    .collect();
                self.capabilities = snapshot.capabilities.into_iter().collect();
                self.turn_queues = snapshot.turn_queues.into_iter().collect();
                self.configs = snapshot.configs.into_iter().collect();
                self.workspace = snapshot.workspace;
                self.status.clear();
                self.snapshot_loaded = true;
                self.session_order_revision += 1;
                self.account_revision += 1;
                self.forget_missing_sessions();
            }
            EngineEvent::AccountUpserted(account) => {
                upsert(&mut self.accounts, account, |a| a.id);
                self.account_revision += 1;
            }
            EngineEvent::AccountRemoved(account) => {
                self.accounts.retain(|known| known.id != account);
                self.usage.remove(&account);
                self.usage_read_at.remove(&account);
                self.spend.remove(&account);
                self.capabilities.remove(&account);
                self.mcp.remove(&account);
                self.account_revision += 1;
            }
            EngineEvent::ProjectUpserted(project) => {
                upsert(&mut self.projects, project, |p| p.id);
                self.session_order_revision += 1;
            }
            EngineEvent::ProjectRemoved(project) => {
                self.projects.retain(|known| known.id != project);
                self.session_order_revision += 1;
            }
            EngineEvent::PromptCommands { session, commands } => {
                self.prompt_commands.insert(session, commands);
            }
            EngineEvent::PromptSuggestion {
                session,
                suggestion,
            } => match suggestion {
                Some(suggestion) => {
                    self.prompt_suggestions.insert(session, suggestion);
                }
                None => {
                    self.prompt_suggestions.remove(&session);
                }
            },
            EngineEvent::SessionUpserted(session) => self.upsert_session(session),
            EngineEvent::SessionRemoved(session) => {
                let manual_identities = self.manual_unread_identity(session);
                self.sessions.retain(|known| known.id != session);
                self.turn_queues.remove(&session);
                self.native_ids.remove(&session);
                self.resume_sessions.remove(&session);
                self.tags.remove(&session);
                self.notes.remove(&session);
                for identity in manual_identities {
                    self.manual_unread.remove(&identity);
                }
                self.session_order_revision += 1;
                self.forget_missing_sessions();
            }
            EngineEvent::TurnQueue { session, entries } => {
                if entries.is_empty() {
                    self.turn_queues.remove(&session);
                } else {
                    self.turn_queues.insert(session, entries);
                }
            }
            EngineEvent::TurnQueueChanges { session, changes } => {
                let empty = {
                    let entries = self.turn_queues.entry(session).or_default();
                    apply_turn_queue_changes(entries, &changes);
                    entries.is_empty()
                };
                if empty {
                    self.turn_queues.remove(&session);
                }
            }
            EngineEvent::TurnQueueCancelled { session, .. } => {
                self.turn_queues.remove(&session);
            }
            EngineEvent::SessionStatus { session, status } => {
                if matches!(status, SessionStatus::Running) {
                    self.prompt_suggestions.remove(&session);
                }
                let was = self.status_of(session);
                if status != was {
                    self.acknowledged_failures.remove(&session);
                }
                self.status.insert(session, status);
            }
            EngineEvent::SessionConfig { session, config } => {
                self.configs.insert(session, config);
            }
            EngineEvent::SessionGoal { session, goal } => match goal {
                Some(goal) => {
                    self.goals.insert(session, goal);
                }
                None => {
                    self.goals.remove(&session);
                }
            },
            EngineEvent::Capabilities {
                account,
                capabilities,
            } => {
                self.capabilities.insert(account, capabilities);
                self.account_revision += 1;
            }
            EngineEvent::SessionReplaced { old, new } => {
                let id = new.id;
                self.sessions.retain(|known| known.id != old);
                upsert(&mut self.sessions, new, |s| s.id);
                if let Some(tags) = self.tags.remove(&old) {
                    self.tags.entry(id).or_insert(tags);
                }
                if let Some(note) = self.notes.remove(&old) {
                    self.notes.entry(id).or_insert(note);
                }
                if let Some(native_id) = self.native_ids.remove(&old) {
                    self.native_ids.insert(id, native_id);
                }
                if let Some(resume_session) = self.resume_sessions.remove(&old) {
                    self.resume_sessions.insert(id, resume_session);
                }
                if let Some(cursor) = self.history_cursors.remove(&old) {
                    self.history_cursors.insert(id, cursor);
                }
                if let Some(base) = self.history_base_seqs.remove(&old) {
                    self.history_base_seqs.insert(id, base);
                }
                if let Some(pending) = self.pending_history_events.remove(&old) {
                    self.pending_history_events.insert(id, pending);
                }
                if self.speculative_history_tails.remove(&old) {
                    self.speculative_history_tails.insert(id);
                }
                if self.forward_syncing.remove(&old) {
                    self.forward_syncing.insert(id);
                }
                if let Some(deferred) = self.deferred_history_events.remove(&old) {
                    self.deferred_history_events.insert(id, deferred);
                }
                if let Some(entries) = self.turn_queues.remove(&old) {
                    self.turn_queues.insert(id, entries);
                }
                if let Some(status) = self.status.remove(&old) {
                    self.status.insert(id, status);
                }
                if self.unread.remove(&old) {
                    self.unread.insert(id);
                }
                if self.manual_unread.remove(&old) {
                    self.manual_unread.insert(id);
                }
                if self.attention_pending.remove(&old) {
                    self.attention_pending.insert(id);
                }
                if self.acknowledged_failures.remove(&old) {
                    self.acknowledged_failures.insert(id);
                }
                if let Some(config) = self.configs.remove(&old) {
                    self.configs.insert(id, config);
                }
                if let Some(goal) = self.goals.remove(&old) {
                    self.goals.insert(id, goal);
                }
                if let Some(transcript) = self.transcripts.remove(&old) {
                    self.transcripts.insert(id, transcript);
                }
                if let Some(commands) = self.prompt_commands.remove(&old) {
                    self.prompt_commands.insert(id, commands);
                }
                if let Some(suggestion) = self.prompt_suggestions.remove(&old) {
                    self.prompt_suggestions.insert(id, suggestion);
                }
                if let Some(usage) = self.token_usage.remove(&old) {
                    self.token_usage.insert(id, usage);
                }
                for thought in [false, true] {
                    if let Some(tail) = self.journaled_text_tails.remove(&(old, thought)) {
                        self.journaled_text_tails.insert((id, thought), tail);
                    }
                }
                self.session_order_revision += 1;
                if self.active == Some(old) {
                    self.active = Some(id);
                }
                for recent in &mut self.recent_sessions {
                    if *recent == old {
                        *recent = id;
                    }
                }
                let mut seen = HashSet::new();
                self.recent_sessions.retain(|session| seen.insert(*session));
                self.forget_missing_sessions();
            }
            EngineEvent::SessionReverted { session, turn } => {
                if let Some(transcript) = self.transcripts.get_mut(&session) {
                    transcript.truncate_to_turn(turn);
                }
                self.refresh_attention(session);
            }
            EngineEvent::SessionCleared { session } => {
                self.prompt_suggestions.remove(&session);
                self.transcripts.insert(session, Transcript::default());
                self.history_cursors.remove(&session);
                self.history_base_seqs.remove(&session);
                self.pending_history_events.remove(&session);
                self.speculative_history_tails.remove(&session);
                self.forward_syncing.remove(&session);
                self.deferred_history_events.remove(&session);
                self.journaled_text_tails.remove(&(session, false));
                self.journaled_text_tails.remove(&(session, true));
                self.token_usage.remove(&session);
                self.goals.remove(&session);
                self.attention_pending.remove(&session);
                self.unread.remove(&session);
                for identity in self.manual_unread_identity(session) {
                    self.manual_unread.remove(&identity);
                }
                self.status.insert(session, SessionStatus::Idle);
            }
            EngineEvent::History {
                session,
                events,
                complete,
                base_seq,
                next_seq,
                cursor_hash,
                reset,
                speculative_tail,
                has_more,
            } => {
                let events_empty = events.is_empty();
                let backward = !reset
                    && cursor_hash != 0
                    && self
                        .history_base_seqs
                        .get(&session)
                        .is_some_and(|base| base_seq < *base)
                    && self.transcripts.contains_key(&session);
                let incremental = !reset
                    && cursor_hash != 0
                    && self
                        .history_cursors
                        .get(&session)
                        .is_some_and(|cursor| cursor.seq == base_seq)
                    && self.transcripts.contains_key(&session);
                let stale_forward = !reset
                    && !backward
                    && !incremental
                    && cursor_hash != 0
                    && base_seq > 0
                    && self.history_cursors.contains_key(&session)
                    && self.transcripts.contains_key(&session);
                if !backward && !stale_forward && (reset || !events.is_empty()) {
                    self.remove_speculative_history_tail(session);
                }
                if reset {
                    self.consume_deferred_history_events(session, &events);
                }
                if backward {
                    let mut transcript = Transcript::default();
                    for event in events {
                        transcript.apply_owned(event);
                    }
                    let count = transcript.items.len();
                    let pending_tool_updates = transcript.take_pending_tool_updates();
                    if let Some(existing) = self.transcripts.get_mut(&session) {
                        for update in pending_tool_updates.into_values() {
                            existing.prepend_pending_tool_update(update);
                        }
                        self.history_prepend = Some((session, count));
                        existing.prepend_items(transcript.items);
                    }
                    self.history_base_seqs.insert(session, base_seq);
                } else if incremental {
                    if let Some(existing) = self.transcripts.get_mut(&session) {
                        let pending = self.pending_history_events.entry(session).or_default();
                        for event in events {
                            let needs_dedup = pending.front().is_some()
                                || self
                                    .deferred_history_events
                                    .get(&session)
                                    .and_then(VecDeque::front)
                                    .is_some();
                            if !needs_dedup {
                                existing.apply_owned(event);
                                continue;
                            }
                            let fingerprint = history_event_fingerprint(&event);
                            let pending_matches =
                                pending.front().map(PendingHistoryEvent::fingerprint)
                                    == Some(fingerprint);
                            if pending_matches {
                                pending.pop_front();
                            }
                            let deferred_front = self
                                .deferred_history_events
                                .get(&session)
                                .and_then(VecDeque::front);
                            let deferred_matches = deferred_front.is_some_and(|deferred| {
                                history_event_fingerprint(deferred) == fingerprint
                            });
                            let deferred_suffix = deferred_front.is_some_and(|deferred| {
                                history_text_includes_deferred(&event, deferred)
                                    && pending.front().map(PendingHistoryEvent::fingerprint)
                                        == Some(history_event_fingerprint(deferred))
                            });
                            let deferred_prefix = deferred_front.is_some_and(|deferred| {
                                history_text_is_a_deferred_prefix(&event, deferred)
                            });
                            let streaming_overlap =
                                text_event_parts(&event).and_then(|(thought, history_text)| {
                                    let deferred_parts = deferred_text_parts(
                                        self.deferred_history_events.get(&session),
                                        thought,
                                    );
                                    let has_deferred_text = deferred_parts.is_some();
                                    let (deferred_text_skip, deferred_text) =
                                        deferred_parts.unwrap_or_default();
                                    let visible =
                                        transcript_text_tail(existing, thought).unwrap_or_default();
                                    if text_parts_start_with(history_text, visible, deferred_text) {
                                        return Some((
                                            visible.len(),
                                            0,
                                            history_text,
                                            thought,
                                            deferred_text_skip,
                                            has_deferred_text,
                                            true,
                                        ));
                                    }
                                    let (combined, fingerprint) = streaming_text_overlap(
                                        history_text,
                                        visible,
                                        deferred_text,
                                        thought,
                                    )?;
                                    (pending.front().map(PendingHistoryEvent::fingerprint)
                                        == Some(fingerprint))
                                    .then_some((
                                        visible.len(),
                                        combined,
                                        history_text,
                                        thought,
                                        deferred_text_skip,
                                        has_deferred_text,
                                        false,
                                    ))
                                });
                            if let Some((
                                visible,
                                combined,
                                history_text,
                                thought,
                                deferred_text_skip,
                                has_deferred,
                                covered,
                            )) = streaming_overlap
                            {
                                if covered {
                                    continue;
                                }
                                if combined < history_text.len() {
                                    self.journaled_text_tails.insert(
                                        (session, thought),
                                        JournaledTextTail {
                                            text: history_text[combined..].to_owned(),
                                            offset: 0,
                                        },
                                    );
                                }
                                if has_deferred
                                    && let Some(deferred) =
                                        self.deferred_history_events.get_mut(&session)
                                {
                                    for _ in 0..=deferred_text_skip {
                                        deferred.pop_front();
                                    }
                                }
                                pending.pop_front();
                                if visible < history_text.len() {
                                    let suffix = history_text[visible..].to_owned();
                                    existing.apply_owned(if thought {
                                        AgentEvent::ThoughtDelta(suffix)
                                    } else {
                                        AgentEvent::TextDelta(suffix)
                                    });
                                }
                            } else if deferred_matches || deferred_suffix {
                                self.deferred_history_events
                                    .get_mut(&session)
                                    .and_then(VecDeque::pop_front);
                                if deferred_suffix && !deferred_matches {
                                    pending.pop_front();
                                }
                                existing.apply_owned(event);
                            } else if !deferred_prefix && !pending_matches {
                                existing.apply_owned(event);
                            }
                        }
                    }
                } else if !stale_forward {
                    let mut transcript = Transcript::default();
                    for event in events {
                        transcript.apply_owned(event);
                    }
                    let local_overlay = |item: &crate::transcript::Item| {
                        matches!(
                            item,
                            crate::transcript::Item::Shell { .. }
                                | crate::transcript::Item::StatusNote(_)
                        )
                    };
                    let mut replace = false;
                    let mut extension = None;
                    let mut prepend = None;
                    if let Some(existing) = self.transcripts.get(&session) {
                        let existing_provider: Vec<_> = existing
                            .items
                            .iter()
                            .filter(|item| !local_overlay(item))
                            .collect();
                        let history_provider: Vec<_> = transcript
                            .items
                            .iter()
                            .filter(|item| !local_overlay(item))
                            .collect();
                        let prefix_len = existing_provider
                            .iter()
                            .zip(&history_provider)
                            .take_while(|(existing, history)| existing == history)
                            .count();
                        if prefix_len == existing_provider.len() {
                            extension = Some(prefix_len);
                        } else if complete && !existing_provider.is_empty() {
                            if history_provider.len() >= existing_provider.len() {
                                let prepend_len = history_provider.len() - existing_provider.len();
                                if history_provider[prepend_len..] == existing_provider[..] {
                                    prepend = Some(prepend_len);
                                }
                            }
                            if prepend.is_none()
                                && let Some(first) = existing_provider.first()
                            {
                                let mut best = None;
                                for (start, candidate) in history_provider.iter().enumerate() {
                                    if candidate != first {
                                        continue;
                                    }
                                    let overlap = history_provider[start..]
                                        .iter()
                                        .zip(&existing_provider)
                                        .take_while(|(history, existing)| history == existing)
                                        .count();
                                    if best.is_none_or(|(_, best_overlap)| overlap > best_overlap) {
                                        best = Some((start, overlap));
                                    }
                                }
                                if let Some((start, overlap)) = best
                                    && overlap > 0
                                {
                                    prepend = Some(start);
                                    if overlap == existing_provider.len() {
                                        extension = Some(start + overlap);
                                    }
                                }
                            }
                        }
                    } else {
                        replace = true;
                    }
                    if replace {
                        self.transcripts.insert(session, transcript);
                    } else if let Some(existing) = self.transcripts.get_mut(&session) {
                        let items: Vec<_> = transcript
                            .items
                            .into_iter()
                            .filter(|item| !local_overlay(item))
                            .collect();
                        if let Some(count) = prepend {
                            self.history_prepend = Some((session, count));
                            existing.prepend_items(items.iter().take(count).cloned());
                        }
                        if let Some(skip) = extension {
                            existing.extend_items(items.into_iter().skip(skip));
                        }
                    }
                }
                if speculative_tail && !stale_forward {
                    self.speculative_history_tails.insert(session);
                }
                if cursor_hash != 0 && (reset || events_empty) {
                    self.history_base_seqs
                        .entry(session)
                        .and_modify(|base| *base = (*base).min(base_seq))
                        .or_insert(base_seq);
                }
                if cursor_hash != 0
                    && (reset || incremental || (!backward && (base_seq == 0 || events_empty)))
                {
                    self.history_cursors.insert(
                        session,
                        hl_core::HistoryCursor {
                            seq: next_seq,
                            hash: cursor_hash,
                        },
                    );
                }
                if has_more {
                    self.forward_syncing.insert(session);
                } else if !backward {
                    self.finish_forward_sync(session);
                }
                self.refresh_attention(session);
            }
            EngineEvent::HistoryError { session, .. } => {
                self.finish_forward_sync(session);
            }
            EngineEvent::RemoteNode {
                node,
                name,
                connected,
            } => {
                self.remote_node = Some(RemoteNode {
                    node,
                    name,
                    connected,
                    sessions: Vec::new(),
                    capabilities: None,
                    load: None,
                });
            }
            EngineEvent::PeerNode {
                node,
                name,
                connected,
                sessions,
                capabilities,
                load,
            } => {
                self.remote_peers.insert(
                    node,
                    RemoteNode {
                        node,
                        name,
                        connected,
                        sessions,
                        capabilities,
                        load,
                    },
                );
            }
            EngineEvent::Launch(_)
            | EngineEvent::LoginLink { .. }
            | EngineEvent::HistorySearch { .. } => {}
            EngineEvent::Agent { session, event } => {
                if matches!(event, AgentEvent::UserMessage(_)) {
                    self.prompt_suggestions.remove(&session);
                }
                let Some(event) =
                    filter_journaled_text_tail(&mut self.journaled_text_tails, session, event)
                else {
                    return;
                };
                if history_durable(&event) && pending_text_kind(&event).is_none() {
                    self.journaled_text_tails.remove(&(session, false));
                    self.journaled_text_tails.remove(&(session, true));
                }
                match event {
                    AgentEvent::UserMessage(_) | AgentEvent::TurnEnded(_) => {
                        self.speculative_history_tails.remove(&session);
                    }
                    _ => self.remove_speculative_history_tail(session),
                }
                if history_durable(&event) {
                    let pending = self.pending_history_events.entry(session).or_default();
                    if pending_text_kind(&event).is_none() {
                        close_pending_text(pending);
                    }
                    push_pending_history_event(pending, &event);
                } else if let Some(pending) = self.pending_history_events.get_mut(&session) {
                    close_pending_text(pending);
                }
                let needs_input = matches!(
                    &event,
                    AgentEvent::PermissionRequest { .. }
                        | AgentEvent::QuestionRequest { .. }
                        | AgentEvent::PlanProposal(_)
                );
                let refresh = matches!(
                    &event,
                    AgentEvent::PermissionResolved { .. }
                        | AgentEvent::QuestionResolved { .. }
                        | AgentEvent::TurnEnded(_)
                        | AgentEvent::Error(_)
                        | AgentEvent::UserMessage(_)
                );
                let error = matches!(&event, AgentEvent::Error(_));
                let defer = self.forward_syncing.contains(&session);
                if defer {
                    push_deferred_history_event(
                        self.deferred_history_events.entry(session).or_default(),
                        event,
                    );
                } else {
                    self.transcripts
                        .entry(session)
                        .or_default()
                        .apply_owned(event);
                }
                if error {
                    self.acknowledged_failures.remove(&session);
                }
                if needs_input {
                    self.attention_pending.insert(session);
                } else if refresh {
                    self.refresh_attention(session);
                }
                if self.active != Some(session) {
                    self.unread.insert(session);
                }
            }
            EngineEvent::TokenUsage { session, usage } => {
                self.token_usage.insert(session, usage);
            }
            EngineEvent::McpStatus { account, servers } => {
                self.mcp.insert(account, servers);
            }
            EngineEvent::Usage { account, state } => {
                if matches!(state, UsageState::Fresh(_)) {
                    self.usage_read_at.insert(account, self.now);
                } else {
                    self.usage_read_at.remove(&account);
                }
                self.usage.insert(account, state);
                self.account_revision += 1;
            }
            EngineEvent::TokenSpend { account, spend } => {
                self.spend.insert(account, spend);
            }
            EngineEvent::SessionBound {
                session,
                native_id,
                resume_session,
            } => {
                self.native_ids.insert(session, native_id);
                self.resume_sessions.insert(session, resume_session);
                if self.manual_unread.contains(&session)
                    || self.manual_unread.contains(&resume_session)
                {
                    self.manual_unread.insert(session);
                    self.manual_unread.insert(resume_session);
                }
            }
            EngineEvent::TokenSpendComplete
            | EngineEvent::ContextUpdated(_)
            | EngineEvent::Notice(_)
            | EngineEvent::ArchiveOrder { .. }
            | EngineEvent::HistoryMatchCounts { .. } => {}
        }
    }

    fn forget_missing_sessions(&mut self) {
        let known: HashSet<SessionId> = self.sessions.iter().map(|session| session.id).collect();
        self.status.retain(|session, _| known.contains(session));
        self.unread.retain(|session| known.contains(session));
        self.attention_pending
            .retain(|session| known.contains(session));
        self.acknowledged_failures
            .retain(|session| known.contains(session));
        self.configs.retain(|session, _| known.contains(session));
        self.goals.retain(|session, _| known.contains(session));
        self.transcripts
            .retain(|session, _| known.contains(session));
        self.native_ids.retain(|session, _| known.contains(session));
        self.resume_sessions
            .retain(|session, _| known.contains(session));
        self.history_cursors
            .retain(|session, _| known.contains(session));
        self.history_base_seqs
            .retain(|session, _| known.contains(session));
        self.pending_history_events
            .retain(|session, _| known.contains(session));
        self.speculative_history_tails
            .retain(|session| known.contains(session));
        self.forward_syncing
            .retain(|session| known.contains(session));
        self.deferred_history_events
            .retain(|session, _| known.contains(session));
        self.token_usage
            .retain(|session, _| known.contains(session));
        self.prompt_suggestions
            .retain(|session, _| known.contains(session));
        self.recent_sessions
            .retain(|session| known.contains(session));
        if self.active.is_some_and(|active| !known.contains(&active)) {
            self.active = None;
        }
    }

    pub fn note_session_visit(&mut self, session: SessionId) {
        self.recent_sessions.retain(|known| *known != session);
        self.recent_sessions.insert(0, session);
        self.recent_sessions.truncate(64);
    }

    pub fn previous_recent_session(
        &self,
        mut available: impl FnMut(SessionId) -> bool,
    ) -> Option<SessionId> {
        self.recent_sessions.iter().copied().find(|session| {
            Some(*session) != self.active && self.session(*session).is_some() && available(*session)
        })
    }

    pub fn account(&self, id: AccountId) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id == id)
    }

    pub fn signed_in(&self, account: &Account) -> bool {
        account.identity.is_some()
            || matches!(
                self.usage.get(&account.id),
                Some(UsageState::Fresh(_) | UsageState::Stale { .. })
            )
    }

    pub fn signed_in_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|account| self.signed_in(account))
    }

    pub fn signed_out_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|account| matches!(self.usage.get(&account.id), Some(UsageState::SignedOut)))
    }

    pub fn usage_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|account| self.usage.contains_key(&account.id) && self.signed_in(account))
    }

    pub fn session_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts.iter().filter(|account| {
            self.capabilities.contains_key(&account.id)
                && !matches!(self.usage.get(&account.id), Some(UsageState::SignedOut))
        })
    }

    pub fn projects(&self) -> impl Iterator<Item = &Project> {
        self.projects.iter()
    }

    pub fn sessions(&self) -> impl Iterator<Item = &SessionMeta> {
        self.sessions.iter()
    }

    #[cfg(test)]
    pub(crate) fn sessions_mut(&mut self) -> impl Iterator<Item = &mut SessionMeta> {
        self.session_order_revision += 1;
        self.sessions.iter_mut()
    }

    pub(crate) fn set_session_branch(&mut self, id: SessionId, branch: Option<String>) {
        if let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) {
            session.branch = branch;
        }
    }

    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.lookup()
            .projects
            .get(&id)
            .and_then(|&index| self.projects.get(index))
    }

    pub fn session(&self, id: SessionId) -> Option<&SessionMeta> {
        self.lookup()
            .sessions
            .get(&id)
            .and_then(|&index| self.sessions.get(index))
    }

    pub fn active_session(&self) -> Option<&SessionMeta> {
        self.active.and_then(|id| self.session(id))
    }

    pub fn active_transcript(&self) -> Option<&Transcript> {
        self.active.and_then(|id| self.transcripts.get(&id))
    }

    fn remove_speculative_history_tail(&mut self, session: SessionId) {
        if self.speculative_history_tails.remove(&session)
            && let Some(transcript) = self.transcripts.get_mut(&session)
            && matches!(
                transcript.items.last(),
                Some(crate::transcript::Item::TurnEnd(_))
            )
        {
            transcript.items.pop();
        }
    }

    pub fn note_local_history_event(&mut self, session: SessionId, event: &AgentEvent) {
        if !history_durable(event) {
            return;
        }
        let pending = self.pending_history_events.entry(session).or_default();
        if pending_text_kind(event).is_none() {
            close_pending_text(pending);
        }
        push_pending_history_event(pending, event);
    }

    pub fn history_base_seq(&self, session: SessionId) -> Option<u64> {
        self.history_base_seqs.get(&session).copied()
    }

    pub fn history_cursor(&self, session: SessionId) -> Option<hl_core::HistoryCursor> {
        self.history_cursors.get(&session).copied()
    }

    fn consume_deferred_history_events(&mut self, session: SessionId, events: &[AgentEvent]) {
        if self
            .deferred_history_events
            .get(&session)
            .is_none_or(|deferred| deferred.is_empty())
        {
            return;
        }
        for event in events {
            let fingerprint = history_event_fingerprint(event);
            if self
                .pending_history_events
                .get(&session)
                .and_then(|pending| pending.front())
                .map(PendingHistoryEvent::fingerprint)
                == Some(fingerprint)
            {
                self.pending_history_events
                    .get_mut(&session)
                    .and_then(VecDeque::pop_front);
            }
            let deferred_front = self
                .deferred_history_events
                .get(&session)
                .and_then(VecDeque::front);
            let deferred_matches = deferred_front
                .is_some_and(|deferred| history_event_fingerprint(deferred) == fingerprint);
            let deferred_suffix = deferred_front.is_some_and(|deferred| {
                history_text_includes_deferred(event, deferred)
                    && self
                        .pending_history_events
                        .get(&session)
                        .and_then(|pending| pending.front())
                        .map(PendingHistoryEvent::fingerprint)
                        == Some(history_event_fingerprint(deferred))
            });
            if deferred_matches || deferred_suffix {
                self.deferred_history_events
                    .get_mut(&session)
                    .and_then(VecDeque::pop_front);
                if deferred_suffix && !deferred_matches {
                    self.pending_history_events
                        .get_mut(&session)
                        .and_then(VecDeque::pop_front);
                }
            }
        }
    }

    pub fn begin_forward_sync(&mut self, session: SessionId) {
        self.forward_syncing.insert(session);
    }

    pub fn forward_syncing(&self, session: SessionId) -> bool {
        self.forward_syncing.contains(&session)
    }

    fn finish_forward_sync(&mut self, session: SessionId) {
        if !self.forward_syncing.remove(&session) {
            return;
        }
        let Some(mut deferred) = self.deferred_history_events.remove(&session) else {
            return;
        };
        let transcript = self.transcripts.entry(session).or_default();
        while let Some(event) = deferred.pop_front() {
            transcript.apply_owned(event);
        }
    }

    pub fn session_tags(&self, session: SessionId) -> &[String] {
        self.tags
            .get(&session)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn has_tag(&self, session: SessionId, tag: &str) -> bool {
        self.tags
            .get(&session)
            .is_some_and(|tags| tags.iter().any(|existing| existing == tag))
    }

    pub fn all_tags(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for session in self.sessions().filter(|meta| !meta.archived) {
            if let Some(tags) = self.tags.get(&session.id) {
                for tag in tags {
                    *counts.entry(tag.clone()).or_insert(0) += 1;
                }
            }
        }
        counts.into_iter().collect()
    }

    pub fn add_tag(&mut self, session: SessionId, tag: String) -> bool {
        let Some(tag) = normalize_tag(&tag) else {
            return false;
        };
        let entry = self.tags.entry(session).or_default();
        if entry.iter().any(|existing| existing == &tag) {
            return false;
        }
        entry.push(tag);
        entry.sort();
        self.session_order_revision += 1;
        true
    }

    pub fn remove_tag(&mut self, session: SessionId, tag: &str) -> bool {
        let Some(tag) = normalize_tag(tag) else {
            return false;
        };
        let Some(entry) = self.tags.get_mut(&session) else {
            return false;
        };
        let before = entry.len();
        entry.retain(|existing| existing != &tag);
        if entry.len() == before {
            return false;
        }
        if entry.is_empty() {
            self.tags.remove(&session);
        }
        self.session_order_revision += 1;
        true
    }

    pub fn apply_tag_prefs(&mut self, prefs: &Prefs) {
        self.tags.clear();
        for (&session, raw_tags) in &prefs.session_tags {
            let mut normalized: Vec<String> = raw_tags
                .iter()
                .filter_map(|tag| normalize_tag(tag))
                .collect();
            normalized.sort();
            normalized.dedup();
            if !normalized.is_empty() {
                self.tags.insert(session, normalized);
            }
        }
        self.session_order_revision += 1;
    }

    pub fn session_note(&self, session: SessionId) -> Option<&str> {
        self.notes.get(&session).map(String::as_str)
    }

    pub fn set_session_note(&mut self, session: SessionId, note: &str) -> bool {
        let normalized = note.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() {
            let changed = self.notes.remove(&session).is_some();
            if changed {
                self.session_order_revision += 1;
            }
            return changed;
        }
        if self.session_note(session) == Some(normalized.as_str()) {
            return false;
        }
        self.notes.insert(session, normalized);
        self.session_order_revision += 1;
        true
    }

    pub fn apply_note_prefs(&mut self, prefs: &Prefs) {
        self.notes.clear();
        for (&session, note) in &prefs.session_notes {
            let normalized = note.split_whitespace().collect::<Vec<_>>().join(" ");
            if !normalized.is_empty() {
                self.notes.insert(session, normalized);
            }
        }
        self.session_order_revision += 1;
    }

    pub fn write_note_prefs(&self, prefs: &mut Prefs) {
        prefs.session_notes = self
            .notes
            .iter()
            .map(|(&session, note)| (session, note.clone()))
            .collect();
    }

    pub fn write_tag_prefs(&self, prefs: &mut Prefs) {
        prefs.session_tags = self
            .tags
            .iter()
            .filter(|(_, tags)| !tags.is_empty())
            .map(|(&session, tags)| (session, tags.clone()))
            .collect();
    }

    pub fn status_of(&self, session: SessionId) -> SessionStatus {
        self.status.get(&session).copied().unwrap_or_default()
    }

    pub fn turn_running(&self, session: SessionId) -> bool {
        matches!(
            self.status_of(session),
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
    }

    pub fn read_state_unread(&self, session: SessionId) -> bool {
        self.unread.contains(&session) || self.manual_unread.contains(&session)
    }

    fn manual_unread_identity(&self, session: SessionId) -> Vec<SessionId> {
        let mut identity = vec![session];
        if let Some(resume_session) = self.resume_sessions.get(&session) {
            identity.push(*resume_session);
        }
        identity.extend(
            self.resume_sessions
                .iter()
                .filter_map(|(bound, resume_session)| {
                    (*resume_session == session).then_some(*bound)
                }),
        );
        identity
    }

    pub fn mark_session_read(&mut self, session: SessionId) -> bool {
        self.unread.remove(&session);
        let mut removed = false;
        for identity in self.manual_unread_identity(session) {
            removed |= self.manual_unread.remove(&identity);
        }
        removed
    }

    pub fn toggle_session_read(&mut self, session: SessionId) -> bool {
        if self.read_state_unread(session) {
            self.unread.remove(&session);
            for identity in self.manual_unread_identity(session) {
                self.manual_unread.remove(&identity);
            }
            false
        } else {
            for identity in self.manual_unread_identity(session) {
                self.manual_unread.insert(identity);
            }
            true
        }
    }

    pub fn apply_unread_prefs(&mut self, prefs: &crate::prefs::Prefs) {
        self.manual_unread = prefs.manual_unread_sessions.iter().copied().collect();
    }

    pub fn write_unread_prefs(&self, prefs: &mut crate::prefs::Prefs) {
        let mut sessions: HashSet<SessionId> = self.manual_unread.iter().copied().collect();
        for session in &self.manual_unread {
            if let Some(resume_session) = self.resume_sessions.get(session) {
                sessions.insert(*resume_session);
            }
        }
        prefs.manual_unread_sessions = sessions.into_iter().collect();
        prefs.manual_unread_sessions.sort_unstable();
    }

    pub fn mark(&self, session: SessionId) -> StatusMark {
        match self.status_of(session) {
            SessionStatus::WaitingPermission => StatusMark::Waiting,
            SessionStatus::Failed => StatusMark::Failed,
            SessionStatus::Running => StatusMark::Running,
            SessionStatus::Idle if self.read_state_unread(session) => StatusMark::Unread,
            SessionStatus::Idle => StatusMark::Idle,
        }
    }

    pub fn attention(&self, session: SessionId) -> Option<Attention> {
        if self.status_of(session) == SessionStatus::WaitingPermission
            || self.attention_pending.contains(&session)
        {
            return Some(Attention::Waiting);
        }
        if self.status_of(session) == SessionStatus::Failed
            && !self.acknowledged_failures.contains(&session)
        {
            return Some(Attention::Failed);
        }
        if self.status_of(session) == SessionStatus::Idle && self.read_state_unread(session) {
            return Some(Attention::Unread);
        }
        None
    }

    pub fn attention_count(&self) -> usize {
        let counts = |session| {
            self.session(session).is_some_and(|meta| {
                !meta.archived && Some(session) != self.active && self.attention(session).is_some()
            })
        };
        let mut count = self
            .status
            .attentional()
            .filter(|&&session| counts(session))
            .count();
        count += self
            .unread
            .iter()
            .filter(|session| !self.status.is_attentional(session))
            .filter(|&&session| counts(session))
            .count();
        count += self
            .manual_unread
            .iter()
            .filter(|session| !self.unread.contains(*session))
            .filter(|session| !self.status.is_attentional(session))
            .filter(|&&session| counts(session))
            .count();
        count += self
            .attention_pending
            .iter()
            .filter(|&&session| {
                !self.read_state_unread(session) && !self.status.is_attentional(&session)
            })
            .filter(|&&session| counts(session))
            .count();
        count
    }

    pub fn attention_inbox(&self) -> Vec<(Attention, &SessionMeta)> {
        let mut inbox: Vec<_> = self
            .sessions()
            .filter(|session| !session.archived)
            .filter(|session| Some(session.id) != self.active)
            .filter_map(|session| self.attention(session.id).map(|need| (need, session)))
            .collect();
        inbox.sort_by(|(a, left), (b, right)| {
            a.cmp(b)
                .then(right.updated_at.cmp(&left.updated_at))
                .then(left.title.cmp(&right.title))
        });
        inbox
    }

    pub fn acknowledge_failure(&mut self, session: SessionId) {
        if self.status_of(session) == SessionStatus::Failed {
            self.acknowledged_failures.insert(session);
        }
    }

    pub fn refresh_attention(&mut self, session: SessionId) {
        let pending = self.transcripts.get(&session).is_some_and(|transcript| {
            transcript.pending_permission().is_some()
                || transcript.pending_question().is_some()
                || transcript.pending_plan().is_some()
        });
        if pending {
            self.attention_pending.insert(session);
        } else {
            self.attention_pending.remove(&session);
        }
    }

    fn upsert_session(&mut self, session: SessionMeta) {
        let revision = self.session_order_revision;
        let lookup = self.lookup();
        let existing = lookup.sessions.get(&session.id).copied();
        drop(lookup);
        let (index, old) = match existing {
            Some(index) => (
                index,
                Some(std::mem::replace(&mut self.sessions[index], session)),
            ),
            None => {
                self.sessions.push(session);
                (self.sessions.len() - 1, None)
            }
        };
        self.session_order_revision += 1;

        let lookup = self.lookup_cache.0.borrow_mut().take();
        if let Some(mut lookup) = lookup
            && lookup.revision == revision
        {
            let lookup_mut = Rc::make_mut(&mut lookup);
            lookup_mut.revision = self.session_order_revision;
            lookup_mut.sessions.insert(self.sessions[index].id, index);
            *self.lookup_cache.0.borrow_mut() = Some(lookup);
        }

        let order = self.session_order_cache.0.borrow_mut().take();
        if let Some(mut order) = order
            && order.revision == revision
        {
            let order_mut = Rc::make_mut(&mut order);
            order_mut.revision = self.session_order_revision;
            let lookup = self.lookup();
            self.move_in_order(order_mut, &lookup, index, old.as_ref());
            *self.session_order_cache.0.borrow_mut() = Some(order);
        }
    }

    fn move_in_order(
        &self,
        order: &mut SessionOrder,
        lookup: &Lookup,
        index: usize,
        old: Option<&SessionMeta>,
    ) {
        let mut touched = Vec::with_capacity(2);
        if let Some(old) = old.filter(|old| !old.archived)
            && let Some(&project_idx) = lookup.projects.get(&old.project)
            && let Some(&group) = order.project_pos.get(project_idx)
        {
            order.groups[group].1.retain(|&known| known != index);
            touched.push(project_idx);
        }
        let session = &self.sessions[index];
        if !session.archived
            && let Some(&project_idx) = lookup.projects.get(&session.project)
            && let Some(&group) = order.project_pos.get(project_idx)
        {
            let sessions = &mut order.groups[group].1;
            let at = sessions.partition_point(|&other| {
                self.session_cmp(other, index) == std::cmp::Ordering::Less
            });
            sessions.insert(at, index);
            touched.push(project_idx);
        }
        touched.dedup();
        let mut moved = Vec::with_capacity(touched.len());
        for project in touched {
            if let Some(&from) = order.project_pos.get(project)
                && from < order.groups.len()
                && order.groups[from].0 == project
            {
                let group = order.groups.remove(from);
                order.projects.remove(from);
                for (pos, &(proj, _)) in order.groups[from..].iter().enumerate() {
                    order.project_pos[proj] = from + pos;
                }
                moved.push(group);
            }
        }
        for group in moved {
            let at = order.groups.partition_point(|other| {
                self.project_cmp(other, &group) == std::cmp::Ordering::Less
            });
            let proj = group.0;
            order.groups.insert(at, group);
            order.projects.insert(at, proj);
            for (pos, &(p, _)) in order.groups[at..].iter().enumerate() {
                order.project_pos[p] = at + pos;
            }
        }
    }

    fn session_cmp(&self, a: usize, b: usize) -> std::cmp::Ordering {
        let a_session = &self.sessions[a];
        let b_session = &self.sessions[b];
        b_session
            .updated_at
            .cmp(&a_session.updated_at)
            .then_with(|| a_session.title.cmp(&b_session.title))
            .then(a.cmp(&b))
    }

    fn project_cmp(&self, a: &(usize, Vec<usize>), b: &(usize, Vec<usize>)) -> std::cmp::Ordering {
        let newest = |group: &(usize, Vec<usize>)| {
            group
                .1
                .first()
                .map(|&session| self.sessions[session].updated_at)
        };
        let a_project = &self.projects[a.0];
        let b_project = &self.projects[b.0];
        newest(b)
            .cmp(&newest(a))
            .then_with(|| a_project.name.cmp(&b_project.name))
            .then(a.0.cmp(&b.0))
    }

    pub fn sessions_of(&self, project: ProjectId) -> Vec<&SessionMeta> {
        let order = self.session_order();
        order
            .groups
            .iter()
            .find(|(candidate, _)| self.projects[*candidate].id == project)
            .map(|(_, sessions)| {
                sessions
                    .iter()
                    .map(|&index| &self.sessions[index])
                    .collect()
            })
            .unwrap_or_default()
    }

    fn session_order(&self) -> Rc<SessionOrder> {
        if let Some(order) = self
            .session_order_cache
            .0
            .borrow()
            .as_ref()
            .filter(|order| order.revision == self.session_order_revision)
            .cloned()
        {
            return order;
        }

        let mut grouped: HashMap<ProjectId, Vec<usize>> = HashMap::new();
        for (index, session) in self.sessions.iter().enumerate() {
            if session.archived {
                continue;
            }
            grouped.entry(session.project).or_default().push(index);
        }
        let mut groups: Vec<(usize, Vec<usize>)> = (0..self.projects.len())
            .map(|project| {
                let mut sessions = grouped
                    .remove(&self.projects[project].id)
                    .unwrap_or_default();
                sessions.sort_unstable_by(|&a, &b| self.session_cmp(a, b));
                (project, sessions)
            })
            .collect();
        groups.sort_unstable_by(|a, b| self.project_cmp(a, b));
        let projects: Vec<usize> = groups.iter().map(|&(project, _)| project).collect();
        let mut project_pos = vec![0; self.projects.len()];
        for (pos, &project) in projects.iter().enumerate() {
            project_pos[project] = pos;
        }
        let order = Rc::new(SessionOrder {
            revision: self.session_order_revision,
            projects,
            groups,
            project_pos,
        });
        *self.session_order_cache.0.borrow_mut() = Some(Rc::clone(&order));
        order
    }

    pub fn projects_newest_first(&self) -> Vec<&Project> {
        self.session_order()
            .projects
            .iter()
            .map(|&index| &self.projects[index])
            .collect()
    }

    pub fn sessions_by_project_newest_first(&self) -> Vec<(&Project, Vec<&SessionMeta>)> {
        self.session_groups_matching(|_| true)
    }

    pub(crate) fn session_at(&self, index: usize) -> &SessionMeta {
        &self.sessions[index]
    }

    pub(crate) fn visit_session_groups_matching(
        &self,
        include: impl Fn(ProjectId) -> bool,
        mut visit: impl FnMut(&Project, &[usize]),
    ) {
        let order = self.session_order();
        for &(project, ref sessions) in &order.groups {
            let project = &self.projects[project];
            if include(project.id) {
                visit(project, sessions);
            }
        }
    }

    pub fn session_groups_matching(
        &self,
        include: impl Fn(ProjectId) -> bool,
    ) -> Vec<(&Project, Vec<&SessionMeta>)> {
        self.session_order()
            .groups
            .iter()
            .filter(|(project, _)| include(self.projects[*project].id))
            .map(|&(project, ref sessions)| {
                (
                    &self.projects[project],
                    sessions
                        .iter()
                        .map(|&index| &self.sessions[index])
                        .collect(),
                )
            })
            .collect()
    }

    pub fn sessions_in_sidebar_order(&self) -> Vec<SessionId> {
        self.sessions_by_project_newest_first()
            .into_iter()
            .flat_map(|(_, sessions)| sessions)
            .map(|session| session.id)
            .collect()
    }

    pub fn usage_summary(&self, account: AccountId, show_remaining: bool) -> String {
        match self.usage.get(&account) {
            None => "no reading yet".into(),
            Some(UsageState::Unavailable(reason)) => reason.clone(),
            Some(UsageState::SignedOut) => "Signed out".into(),
            Some(state) => state
                .windows()
                .iter()
                .map(|window| {
                    let (pct, suffix) = ui::usage_display(window.used_pct, show_remaining);
                    format!("{} {pct:.0}% {suffix}", window.label)
                })
                .collect::<Vec<_>>()
                .join("  "),
        }
    }
}

fn upsert<T, K: PartialEq>(items: &mut Vec<T>, item: T, key: impl Fn(&T) -> K) {
    match items.iter_mut().find(|known| key(known) == key(&item)) {
        Some(known) => *known = item,
        None => items.push(item),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::Snapshot;
    use std::path::PathBuf;

    fn project(index: u128, name: &str) -> Project {
        Project {
            id: ProjectId::from_u128(index),
            root: PathBuf::from(format!("/{name}")),
            name: name.into(),
        }
    }

    fn session(index: u128, project: ProjectId, minutes: i64, archived: bool) -> SessionMeta {
        SessionMeta {
            id: SessionId::from_u128(index),
            account: AccountId::from_u128(1),
            project,
            title: format!("session-{index}"),
            cwd: PathBuf::from("/tmp"),
            branch: None,
            updated_at: Utc::now() - chrono::Duration::minutes(minutes),
            archived,
            worktree: false,
            parent: None,
        }
    }

    #[test]
    fn session_order_refreshes_after_session_upserts() {
        let first = project(1, "first");
        let second = project(2, "second");
        let older = session(3, first.id, 20, false);
        let newer = session(4, second.id, 10, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![first.clone(), second.clone()],
            sessions: vec![older.clone(), newer],
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));

        assert_eq!(
            model.projects_newest_first()[0].id,
            second.id,
            "newest session orders its project first"
        );
        assert_eq!(
            model.sessions_by_project_newest_first()[0].1[0].id,
            SessionId::from_u128(4)
        );

        let mut updated = older;
        updated.updated_at = Utc::now();
        model.apply(EngineEvent::SessionUpserted(updated));

        assert_eq!(
            model.projects_newest_first()[0].id,
            first.id,
            "an upsert invalidates the cached project order"
        );
        assert_eq!(
            model.sessions_by_project_newest_first()[0].1[0].id,
            SessionId::from_u128(3)
        );
    }

    #[test]
    fn snapshots_reset_session_statuses_before_replayed_updates() {
        let project = project(1, "project");
        let session = session(2, project.id, 0, false);
        let snapshot = || {
            EngineEvent::Snapshot(Snapshot {
                accounts: Vec::new(),
                projects: vec![project.clone()],
                sessions: vec![session.clone()],
                usage: Vec::new(),
                capabilities: Vec::new(),
                turn_queues: Vec::new(),
                workspace: None,
                configs: Vec::new(),
                archive_order: Vec::new(),
            })
        };
        let mut model = Model::new(Utc::now());
        model.apply(snapshot());
        model.apply(EngineEvent::SessionStatus {
            session: session.id,
            status: SessionStatus::Running,
        });
        assert_eq!(model.status_of(session.id), SessionStatus::Running);
        model.apply(snapshot());
        assert_eq!(model.status_of(session.id), SessionStatus::Idle);
        model.apply(EngineEvent::SessionStatus {
            session: session.id,
            status: SessionStatus::Running,
        });
        assert_eq!(model.status_of(session.id), SessionStatus::Running);
    }

    #[test]
    fn incremental_session_upserts_match_a_full_rebuild() {
        let projects: Vec<_> = (1..=6)
            .map(|index| project(index, &format!("project-{}", index % 3)))
            .collect();
        let mut sessions: Vec<_> = (0..40)
            .map(|index| {
                session(
                    100 + index,
                    projects[index as usize % projects.len()].id,
                    (index % 7) as i64,
                    index % 9 == 0,
                )
            })
            .collect();
        let base = Utc::now();
        let snapshot = |sessions: &[SessionMeta]| {
            EngineEvent::Snapshot(Snapshot {
                accounts: Vec::new(),
                projects: projects.clone(),
                sessions: sessions.to_vec(),
                usage: Vec::new(),
                capabilities: Vec::new(),
                turn_queues: Vec::new(),
                workspace: None,
                configs: Vec::new(),
                archive_order: Vec::new(),
            })
        };
        let mut model = Model::new(base);
        model.apply(snapshot(&sessions));
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for step in 0..400 {
            let _ = model.sessions_in_sidebar_order();
            let _ = model.session(sessions[0].id);
            let mut changed = if next(5) == 0 {
                session(1000 + step, projects[0].id, 0, false)
            } else {
                sessions[next(sessions.len())].clone()
            };
            changed.updated_at = base - chrono::Duration::minutes(next(6) as i64);
            changed.project = if next(10) == 0 {
                ProjectId::from_u128(99)
            } else {
                projects[next(projects.len())].id
            };
            changed.archived = next(6) == 0;
            if next(3) == 0 {
                changed.title = format!("title-{}", next(4));
            }
            match sessions.iter_mut().find(|known| known.id == changed.id) {
                Some(known) => *known = changed.clone(),
                None => sessions.push(changed.clone()),
            }
            model.apply(EngineEvent::SessionUpserted(changed.clone()));

            let mut rebuilt = Model::new(base);
            rebuilt.apply(snapshot(&sessions));
            assert_eq!(
                model.sessions_in_sidebar_order(),
                rebuilt.sessions_in_sidebar_order(),
                "session order after step {step}"
            );
            let ids = |model: &Model| {
                model
                    .projects_newest_first()
                    .into_iter()
                    .map(|project| project.id)
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                ids(&model),
                ids(&rebuilt),
                "project order after step {step}"
            );
            assert_eq!(model.session(changed.id), Some(&changed));
            assert_eq!(model.sessions().count(), sessions.len());
        }
    }

    #[test]
    fn session_and_project_lookups_refresh_after_upserts() {
        let project = project(1, "first");
        let session = session(2, project.id, 10, false);
        let session_id = session.id;
        let project_id = project.id;
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![project],
            sessions: vec![session],
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));
        assert_eq!(model.session(session_id).unwrap().title, "session-2");
        assert_eq!(model.project(project_id).unwrap().name, "first");

        let mut renamed_session = model.session(session_id).unwrap().clone();
        renamed_session.title = "renamed-session".into();
        model.apply(EngineEvent::SessionUpserted(renamed_session));
        assert_eq!(model.session(session_id).unwrap().title, "renamed-session");

        let mut renamed_project = model.project(project_id).unwrap().clone();
        renamed_project.name = "renamed-project".into();
        model.apply(EngineEvent::ProjectUpserted(renamed_project));
        assert_eq!(model.project(project_id).unwrap().name, "renamed-project");

        model.apply(EngineEvent::SessionRemoved(session_id));
        assert!(model.session(session_id).is_none());
    }

    #[test]
    fn manual_unread_survives_engine_switch_but_not_explicit_removal() {
        let session = SessionId::from_u128(77);
        let mut model = Model::new(Utc::now());
        model.manual_unread.insert(session);

        model.apply(EngineEvent::Snapshot(Snapshot {
            archive_order: vec![],
            configs: vec![],
            accounts: Vec::new(),
            projects: Vec::new(),
            sessions: Vec::new(),
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
        }));
        assert!(model.manual_unread.contains(&session));

        model.apply(EngineEvent::SessionRemoved(session));
        assert!(!model.manual_unread.contains(&session));
    }

    #[test]
    fn history_merges_external_turns_without_overwriting_live_rows() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        let history = |events| EngineEvent::History {
            session: id,
            events,
            complete: false,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        };

        model.apply(history(vec![AgentEvent::UserMessage("old".into())]));
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        model.apply(history(vec![AgentEvent::UserMessage("old".into())]));
        let items = &model.transcripts[&id].items;
        assert!(
            items
                .iter()
                .any(|item| matches!(item, crate::transcript::Item::User(text) if text == "live"))
        );

        model
            .transcripts
            .get_mut(&id)
            .expect("transcript")
            .apply(&AgentEvent::ShellOutput {
                command: "cargo test".into(),
                output: "ok".into(),
                exit_code: Some(0),
                local_only: false,
                verification: true,
            });
        model.apply(history(vec![
            AgentEvent::UserMessage("old".into()),
            AgentEvent::UserMessage("live".into()),
            AgentEvent::TextDelta("external".into()),
        ]));
        let items = &model.transcripts[&id].items;
        assert!(items.iter().any(
            |item| matches!(item, crate::transcript::Item::Assistant(text) if text == "external")
        ));
        assert!(items.iter().any(
            |item| matches!(item, crate::transcript::Item::Shell { command, .. } if command == "cargo test")
        ));

        model.apply(EngineEvent::PromptSuggestion {
            session: id,
            suggestion: Some("stale follow-up".into()),
        });
        model.apply(EngineEvent::SessionCleared { session: id });
        assert!(!model.prompt_suggestions.contains_key(&id));
        model.apply(history(vec![AgentEvent::UserMessage("fresh".into())]));
        assert!(
            model.transcripts[&id]
                .items
                .iter()
                .any(|item| matches!(item, crate::transcript::Item::User(text) if text == "fresh"))
        );
    }

    #[test]
    fn history_delta_appends_only_new_events() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("new".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let users = model.transcripts[&id]
            .items
            .iter()
            .filter(|item| matches!(item, crate::transcript::Item::User(_)))
            .count();
        assert_eq!(users, 2);
        assert_eq!(
            model.history_cursor(id),
            Some(hl_core::HistoryCursor { seq: 2, hash: 22 })
        );
    }

    #[test]
    fn history_delta_skips_matching_live_events_already_shown() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("live".into()),
                AgentEvent::UserMessage("new".into()),
            ],
            complete: false,
            base_seq: 1,
            next_seq: 3,
            cursor_hash: 33,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let count = |text: &str| {
            model.transcripts[&id]
                .items
                .iter()
                .filter(|item| matches!(item, crate::transcript::Item::User(item) if item == text))
                .count()
        };
        assert_eq!(count("live"), 1);
        assert_eq!(count("new"), 1);
    }

    #[test]
    fn history_delta_matches_live_tool_calls_the_journal_marks_completed() {
        use hl_core::{ToolCall, ToolCallId, ToolKind, ToolStatus};
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        let call = |status| {
            AgentEvent::ToolCall(ToolCall {
                id: ToolCallId::new("call-1"),
                kind: ToolKind::Execute,
                title: "run".into(),
                status,
                content: Vec::new(),
            })
        };
        for event in [
            call(ToolStatus::InProgress),
            AgentEvent::TextDelta("one".into()),
            AgentEvent::ToolCall(ToolCall {
                id: ToolCallId::new("call-2"),
                kind: ToolKind::Execute,
                title: "run".into(),
                status: ToolStatus::InProgress,
                content: Vec::new(),
            }),
            AgentEvent::TextDelta("two".into()),
        ] {
            model.apply(EngineEvent::Agent { session: id, event });
        }
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                call(ToolStatus::Completed),
                AgentEvent::TextDelta("one".into()),
                AgentEvent::ToolCall(ToolCall {
                    id: ToolCallId::new("call-2"),
                    kind: ToolKind::Execute,
                    title: "run".into(),
                    status: ToolStatus::Completed,
                    content: Vec::new(),
                }),
                AgentEvent::TextDelta("two".into()),
            ],
            complete: false,
            base_seq: 1,
            next_seq: 5,
            cursor_hash: 55,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["one", "two"]);
    }

    #[test]
    fn history_delta_matches_coalesced_live_text_fragments() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        for text in ["hel", "lo"] {
            model.apply(EngineEvent::Agent {
                session: id,
                event: AgentEvent::TextDelta(text.into()),
            });
        }
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hello".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello"]);
    }

    #[test]
    fn initial_history_load_orders_deferred_live_events_after_history() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });

        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["old", "live"]);
    }

    #[test]
    fn forward_sync_merges_live_text_overlapping_a_longer_journaled_message() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("hel".into()),
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("lo".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hello world".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello world"]);

        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta(" ".into()),
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("world!".into()),
        });
        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello world!"]);
    }

    #[test]
    fn forward_sync_merges_visible_live_text_with_a_longer_journaled_message() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("hel".into()),
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hello world".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello world"]);
    }

    #[test]
    fn forward_sync_ignores_journaled_text_already_visible_live() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("hello".into()),
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hel".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello"]);
    }

    #[test]
    fn forward_sync_reassembles_fragmented_live_text_overlap_matrix() {
        let full = "hello world!";
        for visible_len in 1..6 {
            for deferred_len in 0..5 {
                let id = SessionId::from_u128(1);
                let mut model = Model::new(Utc::now());
                model.apply(EngineEvent::History {
                    session: id,
                    events: vec![AgentEvent::UserMessage("old".into())],
                    complete: false,
                    base_seq: 0,
                    next_seq: 1,
                    cursor_hash: 11,
                    reset: true,
                    speculative_tail: false,
                    has_more: false,
                });
                model.apply(EngineEvent::Agent {
                    session: id,
                    event: AgentEvent::TextDelta(full[..visible_len].into()),
                });
                model.begin_forward_sync(id);
                let deferred_end = visible_len + deferred_len.min(full.len() - visible_len);
                if deferred_end > visible_len {
                    model.apply(EngineEvent::Agent {
                        session: id,
                        event: AgentEvent::TextDelta(full[visible_len..deferred_end].into()),
                    });
                }
                model.apply(EngineEvent::History {
                    session: id,
                    events: vec![AgentEvent::TextDelta(full.into())],
                    complete: false,
                    base_seq: 1,
                    next_seq: 2,
                    cursor_hash: 22,
                    reset: false,
                    speculative_tail: false,
                    has_more: false,
                });
                for byte in full[deferred_end..].chars() {
                    model.apply(EngineEvent::Agent {
                        session: id,
                        event: AgentEvent::TextDelta(byte.to_string()),
                    });
                }
                let assistant: Vec<_> = model.transcripts[&id]
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    assistant,
                    [full],
                    "visible_len={visible_len} deferred_len={deferred_len}"
                );
            }
        }
    }

    #[test]
    fn empty_history_metadata_installs_a_cursor_without_touching_transcript() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        let before = model.transcripts[&id].items.clone();

        model.apply(EngineEvent::History {
            session: id,
            events: Vec::new(),
            complete: false,
            base_seq: 10,
            next_seq: 20,
            cursor_hash: 99,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        assert_eq!(model.transcripts[&id].items, before);
        assert_eq!(model.history_base_seq(id), Some(10));
        assert_eq!(
            model.history_cursor(id),
            Some(hl_core::HistoryCursor { seq: 20, hash: 99 })
        );
    }

    #[test]
    fn forward_sync_merges_deferred_text_behind_a_text_item_start() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextItemStarted,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("lo".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hello world".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        for text in [" wo", "rld"] {
            model.apply(EngineEvent::Agent {
                session: id,
                event: AgentEvent::TextDelta(text.into()),
            });
        }

        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello world"]);
    }

    #[test]
    fn forward_sync_consumes_live_text_already_included_in_a_journaled_message() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        for text in ["li", "ve"] {
            model.apply(EngineEvent::Agent {
                session: id,
                event: AgentEvent::TextDelta(text.into()),
            });
        }
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::TextDelta("missing\n\nlive".into()),
                AgentEvent::UserMessage("later".into()),
            ],
            complete: false,
            base_seq: 1,
            next_seq: 3,
            cursor_hash: 33,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let items = &model.transcripts[&id].items;
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(item, crate::transcript::Item::Assistant(text) if text.contains("live")))
                .count(),
            1
        );
        assert!(
            items
                .iter()
                .any(|item| matches!(item, crate::transcript::Item::User(text) if text == "later"))
        );
    }

    #[test]
    fn forward_sync_does_not_duplicate_a_prefix_of_still_streaming_text() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        for text in ["hel", "lo", "!"] {
            model.apply(EngineEvent::Agent {
                session: id,
                event: AgentEvent::TextDelta(text.into()),
            });
        }
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hello".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello!"]);
    }

    #[test]
    fn stale_forward_chunks_do_not_move_the_cursor_backwards() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("current".into())],
            complete: false,
            base_seq: 0,
            next_seq: 5,
            cursor_hash: 55,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("current".into()),
                AgentEvent::UserMessage("stale".into()),
            ],
            complete: false,
            base_seq: 2,
            next_seq: 3,
            cursor_hash: 33,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        assert_eq!(
            model.history_cursor(id),
            Some(hl_core::HistoryCursor { seq: 5, hash: 55 })
        );
        assert!(
            !model.transcripts[&id]
                .items
                .iter()
                .any(|item| matches!(item, crate::transcript::Item::User(text) if text == "stale"))
        );
    }

    #[test]
    fn reset_history_does_not_forget_already_loaded_earlier_rows() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("newer".into())],
            complete: false,
            base_seq: 3,
            next_seq: 6,
            cursor_hash: 22,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("older".into())],
            complete: false,
            base_seq: 0,
            next_seq: 6,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("newer".into())],
            complete: false,
            base_seq: 3,
            next_seq: 6,
            cursor_hash: 22,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        assert_eq!(model.history_base_seq(id), Some(0));
    }

    #[test]
    fn forward_sync_defers_live_events_until_chunks_complete() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        assert!(
            !model.transcripts[&id]
                .items
                .iter()
                .any(|item| matches!(item, crate::transcript::Item::User(text) if text == "live"))
        );
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("middle".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: true,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: Vec::new(),
            complete: false,
            base_seq: 2,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["old", "middle", "live"]);
    }

    #[test]
    fn forward_sync_uses_journaled_live_events_in_their_original_order() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("live".into()),
                AgentEvent::UserMessage("later".into()),
            ],
            complete: false,
            base_seq: 1,
            next_seq: 3,
            cursor_hash: 33,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["old", "live", "later"]);
    }

    #[test]
    fn deferred_live_events_are_not_duplicated_by_a_later_sync() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: Vec::new(),
            complete: false,
            base_seq: 1,
            next_seq: 1,
            cursor_hash: 11,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("live".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let count = model.transcripts[&id]
            .items
            .iter()
            .filter(|item| matches!(item, crate::transcript::Item::User(text) if text == "live"))
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn live_text_fingerprints_continue_across_a_finished_forward_sync() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        for text in ["hel", "lo"] {
            model.apply(EngineEvent::Agent {
                session: id,
                event: AgentEvent::TextDelta(text.into()),
            });
        }
        model.apply(EngineEvent::History {
            session: id,
            events: Vec::new(),
            complete: false,
            base_seq: 1,
            next_seq: 1,
            cursor_hash: 11,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("!".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("hello!".into())],
            complete: false,
            base_seq: 1,
            next_seq: 2,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let assistant: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::Assistant(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["hello!"]);
    }

    #[test]
    fn reset_history_consumes_deferred_live_events_already_in_the_reset() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("old".into())],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.begin_forward_sync(id);
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("old".into()),
                AgentEvent::UserMessage("live".into()),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 2,
            cursor_hash: 22,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });

        let count = model.transcripts[&id]
            .items
            .iter()
            .filter(|item| matches!(item, crate::transcript::Item::User(text) if text == "live"))
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn backward_history_delta_prepends_the_requested_chunk() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("newer".into())],
            complete: false,
            base_seq: 3,
            next_seq: 6,
            cursor_hash: 22,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("oldest".into()),
                AgentEvent::UserMessage("middle".into()),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 6,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["oldest", "middle", "newer"]);
        assert_eq!(model.history_base_seq(id), Some(0));
    }

    #[test]
    fn backward_history_is_still_applied_after_the_forward_cursor_advances() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("newer".into())],
            complete: false,
            base_seq: 3,
            next_seq: 6,
            cursor_hash: 22,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("live tail".into())],
            complete: false,
            base_seq: 6,
            next_seq: 8,
            cursor_hash: 88,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("older".into())],
            complete: false,
            base_seq: 0,
            next_seq: 6,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["older", "newer", "live tail"]);
        assert_eq!(model.history_base_seq(id), Some(0));
        assert_eq!(
            model.history_cursor(id),
            Some(hl_core::HistoryCursor { seq: 8, hash: 88 })
        );
    }

    #[test]
    fn backward_history_delta_preserves_the_speculative_tail() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("newer".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ],
            complete: false,
            base_seq: 3,
            next_seq: 6,
            cursor_hash: 22,
            reset: true,
            speculative_tail: true,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::UserMessage("older".into())],
            complete: false,
            base_seq: 2,
            next_seq: 6,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        assert_eq!(
            model.transcripts[&id]
                .items
                .iter()
                .filter(|item| matches!(item, crate::transcript::Item::TurnEnd(_)))
                .count(),
            1
        );
    }

    #[test]
    fn backward_history_pages_carry_split_tool_updates() {
        let id = SessionId::from_u128(1);
        let tool = hl_core::ToolCallId::new("split-across-pages");
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::TextDelta("latest output".into())],
            complete: false,
            base_seq: 10,
            next_seq: 12,
            cursor_hash: 22,
            reset: true,
            speculative_tail: true,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::ToolUpdate(hl_core::ToolUpdate {
                id: tool.clone(),
                status: Some(hl_core::ToolStatus::Completed),
                title: Some("finished".into()),
                content: Some(vec![hl_core::ToolContent::Text("output".into())]),
            })],
            complete: false,
            base_seq: 5,
            next_seq: 12,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        assert!(
            !model.transcripts[&id]
                .items
                .iter()
                .any(|item| matches!(item, crate::transcript::Item::Tool(_)))
        );
        model.apply(EngineEvent::History {
            session: id,
            events: vec![AgentEvent::ToolCall(hl_core::ToolCall {
                id: tool,
                kind: hl_core::ToolKind::Execute,
                title: "command".into(),
                status: hl_core::ToolStatus::InProgress,
                content: Vec::new(),
            })],
            complete: false,
            base_seq: 0,
            next_seq: 12,
            cursor_hash: 22,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });

        let call = model.transcripts[&id]
            .items
            .iter()
            .find_map(|item| match item {
                crate::transcript::Item::Tool(call) => Some(call),
                _ => None,
            })
            .expect("missing prepended tool call");
        assert_eq!(call.status, hl_core::ToolStatus::Completed);
        assert_eq!(call.title, "finished");
        assert_eq!(
            call.content,
            vec![hl_core::ToolContent::Text("output".into())]
        );
    }

    #[test]
    fn history_delta_does_not_duplicate_the_virtual_terminal_turn_end() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("old".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 2,
            cursor_hash: 11,
            reset: true,
            speculative_tail: true,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
                AgentEvent::UserMessage("new".into()),
                AgentEvent::TextDelta("answer".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ],
            complete: false,
            base_seq: 2,
            next_seq: 4,
            cursor_hash: 22,
            reset: false,
            speculative_tail: true,
            has_more: false,
        });

        let turn_ends = model.transcripts[&id]
            .items
            .iter()
            .filter(|item| matches!(item, crate::transcript::Item::TurnEnd(_)))
            .count();
        assert_eq!(turn_ends, 2);
        let first_turn_end = items_position(&model, id, 0);
        assert_ne!(first_turn_end, items_position(&model, id, 1));
    }

    fn items_position(model: &Model, id: SessionId, occurrence: usize) -> Option<usize> {
        model.transcripts[&id]
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                matches!(item, crate::transcript::Item::TurnEnd(_)).then_some(index)
            })
            .nth(occurrence)
    }

    #[test]
    fn history_delta_reopens_a_virtual_terminal_for_continued_output() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("question".into()),
                AgentEvent::TextDelta("part one".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 2,
            cursor_hash: 11,
            reset: true,
            speculative_tail: true,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::TextDelta(" part two".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ],
            complete: false,
            base_seq: 2,
            next_seq: 3,
            cursor_hash: 22,
            reset: false,
            speculative_tail: true,
            has_more: false,
        });

        let items = &model.transcripts[&id].items;
        assert!(items.iter().any(
            |item| matches!(item, crate::transcript::Item::Assistant(text) if text == "part one part two")
        ));
        assert_eq!(
            items
                .iter()
                .filter(|item| matches!(item, crate::transcript::Item::TurnEnd(_)))
                .count(),
            1
        );
    }

    #[test]
    fn empty_history_delta_preserves_the_speculative_tail() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("question".into()),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 1,
            cursor_hash: 11,
            reset: true,
            speculative_tail: true,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: Vec::new(),
            complete: false,
            base_seq: 1,
            next_seq: 1,
            cursor_hash: 11,
            reset: false,
            speculative_tail: false,
            has_more: false,
        });
        assert_eq!(
            model.transcripts[&id]
                .items
                .iter()
                .filter(|item| matches!(item, crate::transcript::Item::TurnEnd(_)))
                .count(),
            1
        );
    }

    #[test]
    fn complete_history_prepends_earlier_turns() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("newer question".into()),
                AgentEvent::TextDelta("newer answer".into()),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("older question".into()),
                AgentEvent::TextDelta("older answer".into()),
                AgentEvent::UserMessage("newer question".into()),
                AgentEvent::TextDelta("newer answer".into()),
            ],
            complete: true,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });

        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["older question", "newer question"]);
    }

    #[test]
    fn complete_history_prepends_before_unsaved_live_rows() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("newer question".into()),
                AgentEvent::TextDelta("newer answer".into()),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live question".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("older question".into()),
                AgentEvent::TextDelta("older answer".into()),
                AgentEvent::UserMessage("newer question".into()),
                AgentEvent::TextDelta("newer answer".into()),
            ],
            complete: true,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });

        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(users, ["older question", "newer question", "live question"]);
    }

    #[test]
    fn complete_history_prepends_and_extends_around_a_persisted_live_turn() {
        let id = SessionId::from_u128(1);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("newer question".into()),
                AgentEvent::TextDelta("newer answer".into()),
            ],
            complete: false,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::UserMessage("live question".into()),
        });
        model.apply(EngineEvent::Agent {
            session: id,
            event: AgentEvent::TextDelta("live answer".into()),
        });
        model.apply(EngineEvent::History {
            session: id,
            events: vec![
                AgentEvent::UserMessage("older question".into()),
                AgentEvent::TextDelta("older answer".into()),
                AgentEvent::UserMessage("newer question".into()),
                AgentEvent::TextDelta("newer answer".into()),
                AgentEvent::UserMessage("live question".into()),
                AgentEvent::TextDelta("live answer".into()),
                AgentEvent::UserMessage("latest question".into()),
                AgentEvent::TextDelta("latest answer".into()),
            ],
            complete: true,
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });

        let users: Vec<_> = model.transcripts[&id]
            .items
            .iter()
            .filter_map(|item| match item {
                crate::transcript::Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            users,
            [
                "older question",
                "newer question",
                "live question",
                "latest question"
            ]
        );
    }

    #[test]
    fn attention_count_deduplicates_overlapping_states() {
        let proj = project(1, "app");
        let waiting = session(2, proj.id, 5, false);
        let unread = session(3, proj.id, 4, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![proj],
            sessions: vec![waiting.clone(), unread.clone()],
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));

        model
            .status
            .insert(waiting.id, SessionStatus::WaitingPermission);
        model.unread.insert(waiting.id);
        model.attention_pending.insert(waiting.id);
        model.unread.insert(unread.id);
        model.attention_pending.insert(unread.id);

        assert_eq!(model.attention_count(), 2);
    }

    #[test]
    fn snapshot_loads_session_configs() {
        let proj = project(1, "app");
        let configured = session(2, proj.id, 5, false);
        let config = SessionConfig {
            fast: true,
            ..SessionConfig::default()
        };
        let mut model = Model::new(Utc::now());
        model.configs.insert(
            configured.id,
            SessionConfig {
                model: Some("stale".into()),
                ..SessionConfig::default()
            },
        );

        model.apply(EngineEvent::Snapshot(Snapshot {
            archive_order: vec![],
            accounts: Vec::new(),
            projects: vec![proj],
            sessions: vec![configured.clone()],
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
            configs: vec![(configured.id, config.clone())],
        }));

        assert_eq!(model.configs.get(&configured.id), Some(&config));
    }

    #[test]
    fn session_replaced_migrates_live_session_state() {
        let proj = project(1, "app");
        let first = session(10, proj.id, 5, false);
        let replaced = session(12, proj.id, 1, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![proj],
            sessions: vec![first.clone()],
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));
        model.status.insert(first.id, SessionStatus::Running);
        model.unread.insert(first.id);
        model.attention_pending.insert(first.id);
        model.acknowledged_failures.insert(first.id);
        model.configs.insert(
            first.id,
            SessionConfig {
                model: Some("model".into()),
                ..SessionConfig::default()
            },
        );
        model.goals.insert(
            first.id,
            hl_core::SessionGoal {
                objective: "finish the migration".into(),
                paused: false,
            },
        );
        model.transcripts.insert(first.id, Transcript::default());
        model.prompt_commands.insert(first.id, Vec::new());
        model.token_usage.insert(
            first.id,
            hl_core::TokenUsage {
                input_tokens: 42,
                ..hl_core::TokenUsage::default()
            },
        );
        model.apply(EngineEvent::SessionReplaced {
            old: first.id,
            new: replaced.clone(),
        });

        assert_eq!(
            model.status.get(&replaced.id),
            Some(&SessionStatus::Running)
        );
        assert!(model.status.get(&first.id).is_none());
        assert!(model.unread.contains(&replaced.id));
        assert!(model.attention_pending.contains(&replaced.id));
        assert!(model.acknowledged_failures.contains(&replaced.id));
        assert_eq!(model.configs[&replaced.id].model.as_deref(), Some("model"));
        assert_eq!(model.goals[&replaced.id].objective, "finish the migration");
        assert!(model.transcripts.contains_key(&replaced.id));
        assert!(model.prompt_commands.contains_key(&replaced.id));
        assert_eq!(model.token_usage[&replaced.id].input_tokens, 42);
    }

    #[test]
    fn session_tags_normalize_migrate_and_round_trip_through_prefs() {
        assert_eq!(normalize_tag(" #Bug Fix "), Some("bug-fix".into()));
        assert_eq!(normalize_tag("PR/123"), Some("pr/123".into()));
        assert_eq!(normalize_tag("   #  "), None);
        assert_eq!(normalize_tag(&"a".repeat(25)), None);

        let proj = project(1, "app");
        let first = session(10, proj.id, 5, false);
        let second = session(11, proj.id, 10, false);
        let replaced = session(12, proj.id, 1, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![proj],
            sessions: vec![first.clone(), second.clone()],
            usage: Vec::new(),
            capabilities: Vec::new(),
            turn_queues: Vec::new(),
            workspace: None,
            configs: Vec::new(),
            archive_order: Vec::new(),
        }));

        assert!(model.add_tag(first.id, "#Urgent".into()));
        assert!(!model.add_tag(first.id, "urgent".into()));
        assert!(model.add_tag(first.id, "bug".into()));
        assert!(model.add_tag(second.id, "bug".into()));
        assert_eq!(model.session_tags(first.id), &["bug", "urgent"]);
        assert_eq!(
            model.all_tags(),
            vec![("bug".into(), 2), ("urgent".into(), 1)]
        );

        let mut prefs = Prefs::default();
        model.write_tag_prefs(&mut prefs);
        let mut reloaded = Model::new(Utc::now());
        reloaded.apply_tag_prefs(&prefs);
        assert_eq!(reloaded.session_tags(first.id), &["bug", "urgent"]);

        model.apply(EngineEvent::SessionReplaced {
            old: first.id,
            new: replaced.clone(),
        });
        assert!(model.session_tags(first.id).is_empty());
        assert_eq!(model.session_tags(replaced.id), &["bug", "urgent"]);

        assert!(model.remove_tag(replaced.id, "bug"));
        assert_eq!(model.session_tags(replaced.id), &["urgent"]);
        model.apply(EngineEvent::SessionRemoved(replaced.id));
        assert!(model.session_tags(replaced.id).is_empty());
    }

    #[test]
    fn session_notes_normalize_migrate_and_round_trip_through_prefs() {
        let proj = project(1, "app");
        let first = session(10, proj.id, 5, false);
        let replaced = session(12, proj.id, 1, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::SessionUpserted(first.clone()));

        assert!(model.set_session_note(first.id, "  investigate\n billing   regression  "));
        assert_eq!(
            model.session_note(first.id),
            Some("investigate billing regression")
        );
        assert!(!model.set_session_note(first.id, "investigate billing regression"));

        let mut prefs = Prefs::default();
        model.write_note_prefs(&mut prefs);
        let mut reloaded = Model::new(Utc::now());
        reloaded.apply_note_prefs(&prefs);
        assert_eq!(
            reloaded.session_note(first.id),
            Some("investigate billing regression")
        );

        model.apply(EngineEvent::SessionReplaced {
            old: first.id,
            new: replaced.clone(),
        });
        assert!(model.session_note(first.id).is_none());
        assert_eq!(
            model.session_note(replaced.id),
            Some("investigate billing regression")
        );
        assert!(model.set_session_note(replaced.id, ""));
        assert!(model.session_note(replaced.id).is_none());
    }
}

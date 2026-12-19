use crate::account::{Account, LoginMethod, ProviderId};
use crate::agent::{
    AgentEvent, McpServerStatus, PlanDecision, QuestionAnswers, RevertScope, ReviewTarget,
    SessionGoal, TokenUsage,
};
use crate::capabilities::Capabilities;
use crate::distributed::{NodeCapabilities, NodeLoad, NodeSessionSummary};
use crate::ids::{AccountId, NodeId, ProjectId, RequestId, SessionId, TurnQueueId};
use crate::orchestration::ContextUpdate;
use crate::session::{Project, SessionConfig, SessionMeta, SessionStatus};
use crate::usage::{TokenSpend, UsageState};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

// Bincode encodes enum variants by declaration index. Append new variants; never insert
// them before existing variants in a released protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EngineCommand {
    AddProject {
        root: PathBuf,
    },
    RemoveProject {
        project: ProjectId,
    },
    CreateSession {
        account: AccountId,
        project: ProjectId,
    },
    CreateSessionIn {
        account: AccountId,
        project: ProjectId,
        cwd: PathBuf,
    },
    CreateWorktreeSession {
        account: AccountId,
        project: ProjectId,
        branch: Option<String>,
    },
    ForkSession {
        session: SessionId,
        at_turn: Option<usize>,
    },
    CloneSession {
        session: SessionId,
    },
    CreateSideSession {
        parent: SessionId,
    },
    ChangeDirectory {
        session: SessionId,
        cwd: PathBuf,
    },
    MoveSession {
        session: SessionId,
        project: ProjectId,
    },
    SwitchAccount {
        session: SessionId,
        account: AccountId,
    },
    SetGoal {
        session: SessionId,
        goal: Option<SessionGoal>,
    },
    ImportSession {
        account: AccountId,
        project: ProjectId,
        title: String,
        cwd: PathBuf,
        events: Vec<AgentEvent>,
        #[serde(default)]
        native_id: Option<String>,
        #[serde(default)]
        resume_context: bool,
    },
    HandoffSession {
        session: SessionId,
        node: String,
    },
    RevertSession {
        session: SessionId,
        turn: usize,
        visible_turns: usize,
        scope: RevertScope,
    },
    ClearSession {
        session: SessionId,
    },
    CompactSession {
        session: SessionId,
        instructions: Option<String>,
    },
    RenameSession {
        session: SessionId,
        title: String,
    },
    ArchiveSession {
        session: SessionId,
    },
    UnarchiveSession {
        session: SessionId,
    },
    DeleteSession {
        session: SessionId,
    },
    Prompt {
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
    },
    SteerTurn {
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
    },
    StartReview {
        session: SessionId,
        target: ReviewTarget,
    },
    CancelTurn {
        session: SessionId,
    },
    RespondPermission {
        session: SessionId,
        request: RequestId,
        option: String,
    },
    RespondQuestion {
        session: SessionId,
        request: RequestId,
        answers: QuestionAnswers,
    },
    RespondPlan {
        session: SessionId,
        request: RequestId,
        decision: PlanDecision,
    },
    StopSubagent {
        session: SessionId,
        subagent: String,
    },
    SetSessionConfig {
        session: SessionId,
        setting: SessionSetting,
    },
    RefreshUsage {
        account: Option<AccountId>,
    },
    RefreshTokenSpend {
        account: Option<AccountId>,
    },
    RefreshMcp {
        account: Option<AccountId>,
    },
    ReconnectMcp {
        account: AccountId,
        server: String,
    },
    AddAccount {
        provider: ProviderId,
        label: String,
        method: LoginMethod,
        value: Option<String>,
    },
    RemoveAccount {
        account: AccountId,
    },
    SignIn {
        account: AccountId,
        method: LoginMethod,
        value: Option<String>,
    },
    SignOut {
        account: AccountId,
    },
    RefreshPromptCommands {
        session: SessionId,
    },
    LoadHistory {
        session: SessionId,
    },
    SyncFrom {
        session: SessionId,
        after: HistoryCursor,
        limit: u32,
        tool_content: bool,
        complete: bool,
    },
    SyncBefore {
        session: SessionId,
        before_seq: u64,
        after: HistoryCursor,
        limit: u32,
        tool_content: bool,
        complete: bool,
    },
    LoadHistoryComplete {
        session: SessionId,
    },
    LoadHistoryUncached {
        session: SessionId,
        tool_content: bool,
    },
    LoadHistoryBatch {
        sessions: Vec<SessionId>,
        tool_content: bool,
    },
    LoadHistoryPrefilter {
        session: SessionId,
        query: String,
    },
    CountHistoryBatch {
        sessions: Vec<SessionId>,
        query: String,
        jobs: usize,
    },
    SearchHistory {
        query: String,
        limit: usize,
    },
    OpenInCli {
        session: SessionId,
    },
    LaunchEnded {
        id: u64,
        success: bool,
    },
    Shutdown,
    QueuePrompt {
        session: SessionId,
        id: TurnQueueId,
        text: String,
        attachments: Vec<Attachment>,
    },
    RemoveQueuedPrompt {
        session: SessionId,
        id: TurnQueueId,
    },
    MoveQueuedPrompt {
        session: SessionId,
        id: TurnQueueId,
        position: usize,
    },
    SteerQueuedPrompt {
        session: SessionId,
        id: TurnQueueId,
    },
    EditQueuedPrompt {
        session: SessionId,
        id: TurnQueueId,
        text: String,
        /// `None` preserves the queued prompt's current attachments; `Some` replaces them.
        attachments: Option<Vec<Attachment>>,
    },
    /// Atomically splices attachments, optionally applying the text edit that accompanied the splice.
    SpliceQueuedPromptAttachments {
        session: SessionId,
        id: TurnQueueId,
        /// `None` preserves the queued prompt's current text; `Some` replaces it.
        text: Option<String>,
        /// First attachment index replaced by this splice.
        start: usize,
        /// Number of existing attachments to remove at `start`.
        remove: usize,
        /// Attachments to insert at `start`.
        insert: Vec<Attachment>,
    },
    CancelWorktreeSetup {
        session: SessionId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptCommand {
    pub name: String,
    pub description: String,
    pub prompt: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeLaunch {
    pub id: u64,
    pub title: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    #[serde(default)]
    pub env_remove: Vec<String>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionSetting {
    Model(String),
    Effort(String),
    Mode(String),
    Permission(String),
    Fast(bool),
    ClearModel,
    ClearEffort,
    UsageResume(Option<chrono::DateTime<chrono::Utc>>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Attachment {
    Image { mime: String, data: Arc<Vec<u8>> },
    File(PathBuf),
}

fn default_history_reset() -> bool {
    true
}

/// A position in a session's immutable history event chain.
///
/// `seq` counts durable events. Presentation-only terminal events inferred at
/// the current end of history are not counted until a later user turn makes
/// them durable. `hash` is the chain hash of the event at `seq` and detects
/// rewritten prefixes before a delta is served.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCursor {
    pub seq: u64,
    pub hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySearchHit {
    pub session: SessionId,
    pub title: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub title_match: bool,
    pub snippet: Option<String>,
}

// Bincode encodes enum variants by declaration index. Append new variants; never insert
// them before existing variants in a released protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EngineEvent {
    Snapshot(Snapshot),
    AccountUpserted(Account),
    AccountRemoved(AccountId),
    ProjectUpserted(Project),
    ProjectRemoved(ProjectId),
    SessionUpserted(SessionMeta),
    SessionBound {
        session: SessionId,
        native_id: String,
        resume_session: SessionId,
    },
    SessionRemoved(SessionId),
    SessionReplaced {
        old: SessionId,
        new: SessionMeta,
    },
    SessionReverted {
        session: SessionId,
        turn: usize,
    },
    SessionCleared {
        session: SessionId,
    },
    Launch(NativeLaunch),
    LoginLink {
        account: AccountId,
        url: String,
    },
    SessionStatus {
        session: SessionId,
        status: SessionStatus,
    },
    SessionConfig {
        session: SessionId,
        config: SessionConfig,
    },
    PromptCommands {
        session: SessionId,
        commands: Vec<PromptCommand>,
    },
    SessionGoal {
        session: SessionId,
        goal: Option<SessionGoal>,
    },
    Capabilities {
        account: AccountId,
        capabilities: Capabilities,
    },
    History {
        session: SessionId,
        events: Vec<AgentEvent>,
        #[serde(default)]
        complete: bool,
        #[serde(default)]
        base_seq: u64,
        #[serde(default)]
        next_seq: u64,
        #[serde(default)]
        cursor_hash: u64,
        #[serde(default = "default_history_reset")]
        reset: bool,
        /// Whether the final event is a presentation-only inferred turn ending
        /// rather than a durable event counted by `next_seq`.
        #[serde(default)]
        speculative_tail: bool,
        #[serde(default)]
        has_more: bool,
    },
    HistoryError {
        session: SessionId,
        error: String,
    },
    HistoryMatchCounts {
        counts: Vec<(SessionId, usize)>,
        errors: Vec<(SessionId, String)>,
    },
    HistorySearch {
        query: String,
        hits: Vec<HistorySearchHit>,
    },
    Agent {
        session: SessionId,
        event: AgentEvent,
    },
    TokenUsage {
        session: SessionId,
        usage: TokenUsage,
    },
    McpStatus {
        account: AccountId,
        servers: Vec<McpServerStatus>,
    },
    Usage {
        account: AccountId,
        state: UsageState,
    },
    TokenSpend {
        account: AccountId,
        spend: TokenSpend,
    },
    TokenSpendComplete,
    ContextUpdated(ContextUpdate),
    Notice(Notice),
    RemoteNode {
        node: NodeId,
        name: String,
        connected: bool,
    },
    PeerNode {
        node: NodeId,
        name: String,
        connected: bool,
        sessions: Vec<NodeSessionSummary>,
        #[serde(default)]
        capabilities: Option<NodeCapabilities>,
        #[serde(default)]
        load: Option<NodeLoad>,
    },
    TurnQueue {
        session: SessionId,
        entries: Vec<TurnQueueEntry>,
    },
    TurnQueueChanges {
        session: SessionId,
        changes: Vec<TurnQueueChange>,
    },
    TurnQueueCancelled {
        session: SessionId,
        entries: Vec<TurnQueueEntry>,
    },
    PromptSuggestion {
        session: SessionId,
        suggestion: Option<String>,
    },
    /// Ordered oldest to newest by when each chat was archived.
    ArchiveOrder {
        sessions: Vec<SessionId>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnQueueKind {
    Prompt,
    Compact,
    Review,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnQueueEntry {
    pub id: TurnQueueId,
    pub kind: TurnQueueKind,
    pub text: Arc<str>,
    pub attachment_count: usize,
    /// Host-managed generation for attachment mutations; clients use it to reject stale cached payloads.
    pub attachment_revision: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnQueueChange {
    /// Inserts a missing entry or replaces an existing entry with the same id in place.
    Enqueued {
        entry: TurnQueueEntry,
    },
    Removed {
        id: TurnQueueId,
    },
    Moved {
        id: TurnQueueId,
        position: usize,
    },
    /// Acknowledges a client-generated queue id that never became visible queue state.
    Settled {
        id: TurnQueueId,
    },
}

pub fn apply_turn_queue_changes(entries: &mut Vec<TurnQueueEntry>, changes: &[TurnQueueChange]) {
    for change in changes {
        match change {
            TurnQueueChange::Enqueued { entry } => {
                if let Some(existing) = entries.iter_mut().find(|existing| existing.id == entry.id)
                {
                    *existing = entry.clone();
                } else {
                    entries.push(entry.clone());
                }
            }
            TurnQueueChange::Removed { id } | TurnQueueChange::Settled { id } => {
                if let Some(index) = entries.iter().position(|entry| entry.id == *id) {
                    entries.remove(index);
                }
            }
            TurnQueueChange::Moved { id, position } => {
                if let Some(index) = entries.iter().position(|entry| entry.id == *id)
                    && let Some(entry) = entries.get(index).cloned()
                {
                    entries.remove(index);
                    entries.insert((*position).min(entries.len()), entry);
                }
            }
        }
    }
}

// Bincode encodes struct fields in declaration order without names. Compatibility-sensitive
// additions belong at the end and still require a protocol/journal version decision.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub projects: Vec<Project>,
    pub sessions: Vec<SessionMeta>,
    pub usage: Vec<(AccountId, UsageState)>,
    pub capabilities: Vec<(AccountId, Capabilities)>,
    #[serde(default)]
    pub workspace: Option<ProjectId>,
    #[serde(default)]
    pub turn_queues: Vec<(SessionId, Vec<TurnQueueEntry>)>,
    #[serde(default)]
    pub configs: Vec<(SessionId, SessionConfig)>,
    /// Archived sessions ordered oldest to newest by archive time.
    #[serde(default)]
    pub archive_order: Vec<SessionId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub level: NoticeLevel,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NoticeLevel {
    Info,
    Hint,
    Success,
    Warning,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn variant_index<T: Serialize>(value: &T) -> u32 {
        let bytes = bincode::serialize(value).unwrap();
        u32::from_le_bytes(bytes[..4].try_into().unwrap())
    }

    #[test]
    fn enqueued_turn_queue_changes_update_existing_entries_in_place() {
        let id = TurnQueueId::from_u128(77);
        let other = TurnQueueId::from_u128(78);
        let entry = |text: &str| TurnQueueEntry {
            id,
            kind: TurnQueueKind::Prompt,
            text: text.into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let mut entries = vec![
            entry("before"),
            TurnQueueEntry {
                id: other,
                kind: TurnQueueKind::Prompt,
                text: "other".into(),
                attachment_count: 0,
                attachment_revision: 0,
            },
        ];

        apply_turn_queue_changes(
            &mut entries,
            &[TurnQueueChange::Enqueued {
                entry: entry("after"),
            }],
        );

        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, id);
        assert_eq!(&*entries[0].text, "after");
        assert_eq!(entries[1].id, other);
    }

    #[test]
    fn protocol_bincode_variant_indexes_remain_append_only() {
        assert_eq!(
            variant_index(&EngineCommand::SteerTurn {
                session: SessionId::from_u128(1),
                text: String::new(),
                attachments: Vec::new(),
            }),
            22
        );
        assert_eq!(variant_index(&EngineCommand::Shutdown), 50);
        assert_eq!(
            variant_index(&EngineCommand::EditQueuedPrompt {
                session: SessionId::from_u128(1),
                id: TurnQueueId::from_u128(1),
                text: String::new(),
                attachments: None,
            }),
            55
        );
        assert_eq!(
            variant_index(&EngineCommand::SpliceQueuedPromptAttachments {
                session: SessionId::from_u128(1),
                id: TurnQueueId::from_u128(1),
                text: None,
                start: 0,
                remove: 0,
                insert: Vec::new(),
            }),
            56
        );
        assert_eq!(variant_index(&EngineEvent::TokenSpendComplete), 27);
        assert_eq!(
            variant_index(&EngineEvent::PeerNode {
                node: NodeId::from_u128(1),
                name: "node".into(),
                connected: true,
                sessions: Vec::new(),
                capabilities: None,
                load: None,
            }),
            31
        );
        assert_eq!(variant_index(&SessionSetting::UsageResume(None)), 7);
        assert_eq!(
            variant_index(&EngineEvent::PromptSuggestion {
                session: SessionId::from_u128(1),
                suggestion: None,
            }),
            35
        );
    }
}

pub mod account;
pub mod agent;
pub mod capabilities;
mod codec;
pub mod ids;
pub mod orchestration;
pub mod orchestration_codec;
pub mod orchestration_context_codec;
pub mod orchestration_entry_codec;
pub mod orchestration_update_codec;
pub mod protocol;
pub mod search;
pub mod session;
pub mod usage;

pub use account::{Account, AccountSlot, Identity, LoginMethod, Profile, ProviderId};
pub use agent::{
    AgentEvent, AgentQuestion, FileDiff, McpServerStatus, McpState, PermissionKind,
    PermissionOption, PlanDecision, PlanItem, PlanProposal, PlanStatus, ProviderError,
    QuestionOption, RevertScope, ReviewFinding, ReviewResult, ReviewTarget, SessionGoal,
    StopReason, SubagentInfo, TerminalOutput, TokenUsage, ToolCall, ToolContent, ToolKind,
    ToolStatus, ToolUpdate, append_event_search_text, event_matches_search, event_search_text,
};
pub use capabilities::{Capabilities, ModeInfo, ModelInfo, SlashCommand};
pub use ids::{
    AccountId, OrchestrationRunId, ProjectId, RequestId, SessionId, ToolCallId, WorkerId,
};
pub use orchestration::{
    CloudProvider, ContextEntry, ContextScope, ContextUpdate, ContextUpdateKind, HandoffRecord,
    ORCHESTRATION_SCHEMA_VERSION, OrchestrationEvent, OrchestrationEventKind, OwnershipRecord,
    RunBrief, SharedContext, SharedText, VerificationStatus, WorkerDescriptor, WorkerDriver,
    WorkerLabel, WorkerProvider, WorkerStatus, context_update_json_schema,
    context_update_json_schema_text, orchestration_event_json_schema,
    orchestration_event_json_schema_text, shared_context_json_schema,
    shared_context_json_schema_text,
};
pub use orchestration_codec::{
    CompactEvent, CompactEventBatch, CompactEventIter, CompactEventVisitor, CompactTimestamp,
    EventCodecError, MAX_COMPRESSED_EVENT_BATCH_EXPANSION, decode_event_batch,
    decode_event_batch_lz4, decode_event_batch_lz4_with_limit, encode_event_batch,
    encode_event_batch_lz4, scan_event_batch, scan_event_batch_lz4,
};
pub use orchestration_context_codec::{
    ContextCodecError, ContextEntryVisitor, MAX_COMPRESSED_SHARED_CONTEXT_EXPANSION,
    SharedContextVisitor, decode_shared_context, decode_shared_context_lz4,
    decode_shared_context_lz4_with_limit, encode_shared_context, encode_shared_context_lz4,
    scan_shared_context, scan_shared_context_entries, scan_shared_context_entries_lz4,
    scan_shared_context_lz4, scan_shared_context_metadata,
};
pub use orchestration_entry_codec::{
    ContextEntryJournalVisitor, DEFAULT_ENTRY_JOURNAL_ROW_LIMIT, EntryJournalCodecError,
    MAX_COMPRESSED_ENTRY_JOURNAL_EXPANSION, decode_context_entry_journal,
    decode_context_entry_journal_lz4, decode_context_entry_journal_lz4_with_limit,
    decode_context_entry_journal_lz4_with_row_limit, decode_context_entry_journal_with_row_limit,
    encode_context_entry_journal, encode_context_entry_journal_lz4, scan_context_entry_journal,
    scan_context_entry_journal_lz4, scan_context_entry_journal_lz4_with_row_limit,
    scan_context_entry_journal_with_row_limit,
};
pub use orchestration_update_codec::{
    ContextUpdateCodecError, ContextUpdateJournalVisitor, MAX_COMPRESSED_CONTEXT_UPDATE_EXPANSION,
    decode_context_update_journal, decode_context_update_journal_lz4,
    decode_context_update_journal_lz4_with_limit, encode_context_update_journal,
    encode_context_update_journal_lz4, scan_context_update_journal,
    scan_context_update_journal_lz4,
};
pub use protocol::{
    Attachment, EngineCommand, EngineEvent, HistorySearchHit, NativeLaunch, Notice, NoticeLevel,
    PromptCommand, SessionSetting, Snapshot,
};
pub use search::{
    contains_ascii_case_insensitive, contains_search_folded, contains_search_folded_with_scratch,
    find_ascii_case_insensitive, find_search_span, fold_search_text, is_combining_mark,
    map_folded_span, push_search_folded,
};
pub use session::{Project, SessionConfig, SessionMeta, SessionStatus};
pub use usage::{TokenSpend, UsageState, UsageWindow};

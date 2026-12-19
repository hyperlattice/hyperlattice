pub mod account;
pub mod agent;
pub mod capabilities;
mod codec;
pub mod distributed;
pub mod ids;
pub mod orchestration;
pub mod orchestration_codec;
pub mod orchestration_context_codec;
pub mod orchestration_entry_codec;
pub mod orchestration_update_codec;
pub mod paths;
pub mod placement;
pub mod protocol;
pub mod session;
pub mod usage;

pub use account::{Account, AccountSlot, Identity, LoginMethod, Profile, ProviderId};
pub use agent::{
    AgentEvent, AgentQuestion, FileDiff, McpServerStatus, McpState, PermissionKind,
    PermissionOption, PlanDecision, PlanItem, PlanProposal, PlanStatus, ProviderError,
    QuestionAnswers, QuestionOption, RevertScope, ReviewFinding, ReviewResult, ReviewTarget,
    SessionGoal, StopReason, SubagentInfo, TerminalOutput, TokenUsage, ToolCall, ToolContent,
    ToolKind, ToolStatus, ToolUpdate, append_event_search_text, event_matches_search,
    event_search_text, fold_search_text, fold_search_text_preserving_punctuation,
    folded_search_range, original_span_for_folded_match,
};
pub use capabilities::{Capabilities, ModeInfo, ModelInfo, SlashCommand};
pub use distributed::{
    GlobalPaneId, GlobalSessionId, NodeAccountStatus, NodeCapabilities, NodeLoad,
    NodeSessionSummary, NodeStatus, PlacementConstraints, PtyResizePolicy, place_node,
    placement_decision_with_tie_seed, placement_outcome, placement_outcome_with_tie_seed,
    placement_score,
};
pub use ids::{
    AccountId, NodeId, NodeName, OrchestrationRunId, ProjectId, RequestId, SessionId, ToolCallId,
    TurnQueueId, WorkerId,
};
pub use orchestration::{
    CloudProvider, ContextEntry, ContextEntrySummary, ContextScope, ContextUpdate,
    ContextUpdateKind, HandoffRecord, ORCHESTRATION_SCHEMA_VERSION, OrchestrationEvent,
    OrchestrationEventKind, OwnershipRecord, RunBrief, SharedContext, SharedContextSnapshot,
    SharedText, VerificationStatus, WorkerDescriptor, WorkerDriver, WorkerLabel, WorkerProvider,
    WorkerStatus, context_update_json_schema, context_update_json_schema_text,
    orchestration_event_json_schema, orchestration_event_json_schema_text,
    shared_context_json_schema, shared_context_json_schema_text,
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
pub use placement::{
    NodeAccountCapability, NodeAdvertisement, NodeIndex, NodeRejection, PlacementDecision,
    PlacementOutcome, PlacementRequest, PlacementScore, WorkerPlacement,
};
pub use protocol::{
    Attachment, EngineCommand, EngineEvent, HistoryCursor, HistorySearchHit, NativeLaunch, Notice,
    NoticeLevel, PromptCommand, SessionSetting, Snapshot, TurnQueueChange, TurnQueueEntry,
    TurnQueueKind, apply_turn_queue_changes,
};
pub use session::{
    Project, SessionConfig, SessionMeta, SessionStatus, clean_session_title, display_session_title,
    is_opaque_session_id,
};
pub use usage::{TokenSpend, UsageState, UsageWindow, compare_quota_headroom};

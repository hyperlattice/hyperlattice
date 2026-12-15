use crate::account::{AccountSlot, ProviderId};
use crate::ids::{AccountId, OrchestrationRunId, ProjectId, SessionId, WorkerId};
use crate::placement::WorkerPlacement;
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

pub const ORCHESTRATION_SCHEMA_VERSION: u32 = 1;

fn is_false(value: &bool) -> bool {
    !*value
}

/// Immutable text shared across orchestration fan-out paths without copying.
pub type SharedText = Arc<str>;

#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct WorkerLabel(pub SharedText);

impl WorkerLabel {
    pub fn new(value: impl AsRef<str>) -> Self {
        Self(Arc::from(value.as_ref()))
    }
}

impl fmt::Display for WorkerLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkerProvider {
    Codex,
    Claude,
    Devin,
    Cursor,
    Hyperlattice,
}

impl WorkerProvider {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Devin => "devin",
            Self::Cursor => "cursor",
            Self::Hyperlattice => "hyperlattice",
        }
    }
}

impl WorkerProvider {
    /// Parses either a provider-relative slot (`main`/`alt`) or a full slot slug
    /// (`codex-main`, `devin-alt`, ...) for this worker provider.
    pub fn parse_account_slot(self, value: &str) -> Option<AccountSlot> {
        let value = value.trim();
        AccountSlot::ALL.into_iter().find(|slot| {
            let provider_matches = self == Self::Hyperlattice
                || slot.provider().slug().eq_ignore_ascii_case(self.slug());
            let full_slug = slot.slug().eq_ignore_ascii_case(value);
            let provider_relative_label =
                self != Self::Hyperlattice && slot.label().eq_ignore_ascii_case(value);
            provider_matches && (full_slug || provider_relative_label)
        })
    }
}

impl fmt::Display for WorkerProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

impl std::str::FromStr for WorkerProvider {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "codex" => Ok(Self::Codex),
            "claude" => Ok(Self::Claude),
            "devin" => Ok(Self::Devin),
            "cursor" => Ok(Self::Cursor),
            "hyperlattice" => Ok(Self::Hyperlattice),
            _ => Err(()),
        }
    }
}

impl From<ProviderId> for WorkerProvider {
    fn from(provider: ProviderId) -> Self {
        match provider {
            ProviderId::Codex => Self::Codex,
            ProviderId::Claude => Self::Claude,
            ProviderId::Devin => Self::Devin,
            ProviderId::Cursor => Self::Cursor,
        }
    }
}

impl WorkerProvider {
    pub fn as_account_provider(self) -> Option<ProviderId> {
        match self {
            Self::Codex => Some(ProviderId::Codex),
            Self::Claude => Some(ProviderId::Claude),
            Self::Devin => Some(ProviderId::Devin),
            Self::Cursor => Some(ProviderId::Cursor),
            Self::Hyperlattice => None,
        }
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum CloudProvider {
    Devin,
}

impl CloudProvider {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Devin => "devin",
        }
    }
}

impl fmt::Display for CloudProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

impl std::str::FromStr for CloudProvider {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "devin" => Ok(Self::Devin),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerDriver {
    Structured {
        provider: WorkerProvider,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<AccountId>,
        #[serde(default, skip_serializing_if = "is_false")]
        provider_wide_account: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<SharedText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<SharedText>,
        #[serde(default, skip_serializing_if = "is_false")]
        clear_model: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        clear_effort: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<SessionId>,
    },
    #[serde(rename = "pty")]
    PtyMux {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<SharedText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SharedText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane: Option<SharedText>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        command: Vec<SharedText>,
    },
    Cloud {
        provider: CloudProvider,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_session_id: Option<SharedText>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote_url: Option<SharedText>,
    },
}

impl WorkerDriver {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Structured { .. } => "structured",
            Self::PtyMux { .. } => "pty",
            Self::Cloud { .. } => "cloud",
        }
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    #[default]
    Idle,
    Running,
    WaitingForApproval,
    WaitingForInput,
    Done,
    Failed,
    Cancelled,
}

impl WorkerStatus {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::WaitingForInput => "waiting_for_input",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for WorkerStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkerDescriptor {
    pub id: WorkerId,
    pub label: WorkerLabel,
    pub driver: WorkerDriver,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owns: Vec<SharedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<SharedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<WorkerPlacement>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OrchestrationEventKind {
    WorkerSpawned {
        run: OrchestrationRunId,
        worker: Box<WorkerDescriptor>,
        at: DateTime<Utc>,
    },
    WorkerStatusChanged {
        run: OrchestrationRunId,
        worker: WorkerId,
        status: WorkerStatus,
        at: DateTime<Utc>,
    },
    WorkerOutputDelta {
        run: OrchestrationRunId,
        worker: WorkerId,
        text: SharedText,
        at: DateTime<Utc>,
    },
    WorkerCompleted {
        run: OrchestrationRunId,
        worker: WorkerId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<SharedText>,
        at: DateTime<Utc>,
    },
    ContextUpdated {
        run: OrchestrationRunId,
        key: SharedText,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author_worker: Option<WorkerId>,
        version: u64,
        at: DateTime<Utc>,
    },
}

#[derive(Debug)]
struct OrchestrationEventInner {
    kind: OrchestrationEventKind,
    serialized_json: OnceLock<SharedText>,
}

/// Cheaply cloneable immutable event handle used for fan-out to workers and subscribers.
#[derive(Clone, Debug)]
pub struct OrchestrationEvent(Arc<OrchestrationEventInner>);

impl OrchestrationEvent {
    pub fn new(kind: OrchestrationEventKind) -> Self {
        Self(Arc::new(OrchestrationEventInner {
            kind,
            serialized_json: OnceLock::new(),
        }))
    }

    /// Returns the canonical JSON encoding, serialized lazily once and shared by
    /// every clone of this immutable event.
    pub fn serialized_json(&self) -> SharedText {
        self.0
            .serialized_json
            .get_or_init(|| {
                Arc::from(
                    serde_json::to_string(&self.0.kind)
                        .expect("orchestration event should serialize as JSON"),
                )
            })
            .clone()
    }

    pub fn worker_spawned(
        run: OrchestrationRunId,
        worker: WorkerDescriptor,
        at: DateTime<Utc>,
    ) -> Self {
        Self::new(OrchestrationEventKind::WorkerSpawned {
            run,
            worker: Box::new(worker),
            at,
        })
    }

    pub fn worker_status_changed(
        run: OrchestrationRunId,
        worker: WorkerId,
        status: WorkerStatus,
        at: DateTime<Utc>,
    ) -> Self {
        Self::new(OrchestrationEventKind::WorkerStatusChanged {
            run,
            worker,
            status,
            at,
        })
    }

    pub fn worker_output_delta(
        run: OrchestrationRunId,
        worker: WorkerId,
        text: SharedText,
        at: DateTime<Utc>,
    ) -> Self {
        Self::new(OrchestrationEventKind::WorkerOutputDelta {
            run,
            worker,
            text,
            at,
        })
    }

    pub fn worker_completed(
        run: OrchestrationRunId,
        worker: WorkerId,
        exit_code: Option<i32>,
        at: DateTime<Utc>,
    ) -> Self {
        Self::worker_completed_with_error(run, worker, exit_code, None, at)
    }

    pub fn worker_completed_with_error(
        run: OrchestrationRunId,
        worker: WorkerId,
        exit_code: Option<i32>,
        error: Option<SharedText>,
        at: DateTime<Utc>,
    ) -> Self {
        Self::new(OrchestrationEventKind::WorkerCompleted {
            run,
            worker,
            exit_code,
            error,
            at,
        })
    }

    pub fn context_updated(
        run: OrchestrationRunId,
        key: SharedText,
        author_worker: Option<WorkerId>,
        version: u64,
        at: DateTime<Utc>,
    ) -> Self {
        Self::new(OrchestrationEventKind::ContextUpdated {
            run,
            key,
            author_worker,
            version,
            at,
        })
    }
}

impl PartialEq for OrchestrationEvent {
    fn eq(&self, other: &Self) -> bool {
        self.0.kind == other.0.kind
    }
}

impl Serialize for OrchestrationEvent {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.kind.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OrchestrationEvent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        OrchestrationEventKind::deserialize(deserializer).map(Self::new)
    }
}

impl JsonSchema for OrchestrationEvent {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("OrchestrationEvent")
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        OrchestrationEventKind::json_schema(generator)
    }
}

impl Deref for OrchestrationEvent {
    type Target = OrchestrationEventKind;

    fn deref(&self) -> &Self::Target {
        &self.0.kind
    }
}

impl From<OrchestrationEventKind> for OrchestrationEvent {
    fn from(kind: OrchestrationEventKind) -> Self {
        Self::new(kind)
    }
}

/// Run- or project-scoped namespace for shared context records.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ContextScope {
    Run(OrchestrationRunId),
    Project(ProjectId),
}

impl ContextScope {
    pub fn storage_key(self) -> String {
        self.to_string()
    }
}

impl fmt::Display for ContextScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Run(run) => write!(f, "run:{run}"),
            Self::Project(project) => write!(f, "project:{project}"),
        }
    }
}

impl std::str::FromStr for ContextScope {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let (kind, id) = value
            .split_once(':')
            .ok_or_else(|| "scope must be run:<uuid> or project:<uuid>".to_owned())?;
        match kind {
            "run" => id
                .parse::<OrchestrationRunId>()
                .map(Self::Run)
                .map_err(|error| format!("invalid run id: {error}")),
            "project" => id
                .parse::<ProjectId>()
                .map(Self::Project)
                .map_err(|error| format!("invalid project id: {error}")),
            _ => Err("scope must be run:<uuid> or project:<uuid>".to_owned()),
        }
    }
}

/// Kind of shared-context mutation reported by a context update record.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ContextUpdateKind {
    RunCreated,
    Brief,
    Entry,
    Handoff,
    Ownership,
}

impl ContextUpdateKind {
    pub fn slug(self) -> &'static str {
        match self {
            Self::RunCreated => "run_created",
            Self::Brief => "brief",
            Self::Entry => "entry",
            Self::Handoff => "handoff",
            Self::Ownership => "ownership",
        }
    }
}

impl fmt::Display for ContextUpdateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

impl std::str::FromStr for ContextUpdateKind {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "run_created" => Ok(Self::RunCreated),
            "brief" => Ok(Self::Brief),
            "entry" => Ok(Self::Entry),
            "handoff" => Ok(Self::Handoff),
            "ownership" => Ok(Self::Ownership),
            _ => Err(()),
        }
    }
}

/// Append-only shared-context mutation used by blackboard storage, watch streams, and sync.
///
/// `subject` is the entry key for entry updates or the worker label for handoff/ownership
/// updates when that label is more useful than the canonical worker ID alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextUpdate {
    pub sequence: u64,
    pub scope: ContextScope,
    pub kind: ContextUpdateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<SharedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<WorkerId>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunBrief {
    #[serde(default)]
    pub goal: SharedText,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<SharedText>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_commands: Vec<SharedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OwnershipRecord {
    pub worker: WorkerId,
    pub label: WorkerLabel,
    pub worktree: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<SharedText>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub globs: Vec<SharedText>,
}

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    #[default]
    Unknown,
    Ok,
    Blocked,
    Failed,
}

impl VerificationStatus {
    pub fn slug(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Ok => "ok",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for VerificationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.slug())
    }
}

impl std::str::FromStr for VerificationStatus {
    type Err = ();

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "unknown" => Ok(Self::Unknown),
            "ok" => Ok(Self::Ok),
            "blocked" => Ok(Self::Blocked),
            "failed" => Ok(Self::Failed),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HandoffRecord {
    pub worker: WorkerId,
    pub summary: SharedText,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<SharedText>,
    pub verification_status: VerificationStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_questions: Vec<SharedText>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextEntry {
    pub key: SharedText,
    pub value: SharedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextEntrySummary {
    pub key: SharedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SharedContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<OrchestrationRunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<RunBrief>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ownership: Vec<OwnershipRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<HandoffRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<ContextEntry>,
}

impl SharedContext {
    pub fn snapshot(&self) -> SharedContextSnapshot {
        SharedContextSnapshot::new(self.clone())
    }

    pub fn into_snapshot(self) -> SharedContextSnapshot {
        SharedContextSnapshot::new(self)
    }

    pub fn entry(&self, key: &str) -> Option<&ContextEntry> {
        self.entries.iter().find(|entry| entry.key.as_ref() == key)
    }

    pub fn handoff(&self, worker: WorkerId) -> Option<&HandoffRecord> {
        self.handoffs
            .iter()
            .find(|handoff| handoff.worker == worker)
    }

    pub fn ownership(&self, worker: WorkerId) -> Option<&OwnershipRecord> {
        self.ownership.iter().find(|record| record.worker == worker)
    }
}

#[derive(Debug)]
struct SharedContextSnapshotInner {
    context: SharedContext,
    entry_order: OnceLock<Box<[usize]>>,
    handoff_order: OnceLock<Box<[usize]>>,
    ownership_order: OnceLock<Box<[usize]>>,
    serialized_json: OnceLock<SharedText>,
}

/// Cheaply cloneable immutable shared-context snapshot for fan-out to workers.
///
/// Lookup indexes are built lazily and shared by every clone of the snapshot.
#[derive(Clone, Debug)]
pub struct SharedContextSnapshot(Arc<SharedContextSnapshotInner>);

impl SharedContextSnapshot {
    pub fn new(context: SharedContext) -> Self {
        Self(Arc::new(SharedContextSnapshotInner {
            context,
            entry_order: OnceLock::new(),
            handoff_order: OnceLock::new(),
            ownership_order: OnceLock::new(),
            serialized_json: OnceLock::new(),
        }))
    }

    fn entry_order(&self) -> &[usize] {
        self.0.entry_order.get_or_init(|| {
            sorted_entry_order(&self.0.context.entries, |left, right| {
                left.key.as_ref().cmp(right.key.as_ref())
            })
        })
    }

    fn handoff_order(&self) -> &[usize] {
        self.0.handoff_order.get_or_init(|| {
            sorted_entry_order(&self.0.context.handoffs, |left, right| {
                left.worker.cmp(&right.worker)
            })
        })
    }

    fn ownership_order(&self) -> &[usize] {
        self.0.ownership_order.get_or_init(|| {
            sorted_entry_order(&self.0.context.ownership, |left, right| {
                left.worker.cmp(&right.worker)
            })
        })
    }

    /// Returns the canonical JSON encoding, serialized lazily once and shared by
    /// every clone of this immutable snapshot.
    pub fn serialized_json(&self) -> SharedText {
        self.0
            .serialized_json
            .get_or_init(|| {
                Arc::from(
                    serde_json::to_string(&self.0.context)
                        .expect("shared context should serialize as JSON"),
                )
            })
            .clone()
    }

    pub fn entry(&self, key: &str) -> Option<&ContextEntry> {
        let entries = &self.0.context.entries;
        let order = self.entry_order();
        let position = order
            .binary_search_by(|index| entries[*index].key.as_ref().cmp(key))
            .ok()?;
        Some(&entries[order[position]])
    }

    pub fn handoff(&self, worker: WorkerId) -> Option<&HandoffRecord> {
        let handoffs = &self.0.context.handoffs;
        let order = self.handoff_order();
        let position = order
            .binary_search_by(|index| handoffs[*index].worker.cmp(&worker))
            .ok()?;
        Some(&handoffs[order[position]])
    }

    pub fn ownership(&self, worker: WorkerId) -> Option<&OwnershipRecord> {
        let ownership = &self.0.context.ownership;
        let order = self.ownership_order();
        let position = order
            .binary_search_by(|index| ownership[*index].worker.cmp(&worker))
            .ok()?;
        Some(&ownership[order[position]])
    }
}

fn sorted_entry_order<T>(
    entries: &[T],
    compare: impl Fn(&T, &T) -> std::cmp::Ordering,
) -> Box<[usize]> {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|left, right| compare(&entries[*left], &entries[*right]));
    order.dedup_by(|right, left| {
        compare(&entries[*left], &entries[*right]) == std::cmp::Ordering::Equal
    });
    order.into_boxed_slice()
}

impl Default for SharedContextSnapshot {
    fn default() -> Self {
        Self::new(SharedContext::default())
    }
}

impl PartialEq for SharedContextSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.0.context == other.0.context
    }
}

impl Serialize for SharedContextSnapshot {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.context.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SharedContextSnapshot {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        SharedContext::deserialize(deserializer).map(Self::new)
    }
}

impl JsonSchema for SharedContextSnapshot {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("SharedContextSnapshot")
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        SharedContext::json_schema(generator)
    }
}

impl Deref for SharedContextSnapshot {
    type Target = SharedContext;

    fn deref(&self) -> &Self::Target {
        &self.0.context
    }
}

impl From<SharedContext> for SharedContextSnapshot {
    fn from(context: SharedContext) -> Self {
        Self::new(context)
    }
}

/// Returns the process-wide cached orchestration event schema.
pub fn orchestration_event_json_schema() -> &'static schemars::Schema {
    static SCHEMA: OnceLock<schemars::Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| schemars::schema_for!(OrchestrationEvent))
}

/// Returns the process-wide cached shared-context schema.
pub fn shared_context_json_schema() -> &'static schemars::Schema {
    static SCHEMA: OnceLock<schemars::Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| schemars::schema_for!(SharedContext))
}

/// Returns the cached canonical JSON encoding of the orchestration event schema.
pub fn orchestration_event_json_schema_text() -> SharedText {
    static SCHEMA_JSON: OnceLock<SharedText> = OnceLock::new();
    SCHEMA_JSON
        .get_or_init(|| {
            Arc::from(
                serde_json::to_string(orchestration_event_json_schema())
                    .expect("orchestration event schema should serialize as JSON"),
            )
        })
        .clone()
}

/// Returns the process-wide cached shared-context update schema.
pub fn context_update_json_schema() -> &'static schemars::Schema {
    static SCHEMA: OnceLock<schemars::Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| schemars::schema_for!(ContextUpdate))
}

/// Returns the cached canonical JSON encoding of the shared-context update schema.
pub fn context_update_json_schema_text() -> SharedText {
    static SCHEMA_JSON: OnceLock<SharedText> = OnceLock::new();
    SCHEMA_JSON
        .get_or_init(|| {
            Arc::from(
                serde_json::to_string(context_update_json_schema())
                    .expect("context update schema should serialize as JSON"),
            )
        })
        .clone()
}

/// Returns the cached canonical JSON encoding of the shared-context schema.
pub fn shared_context_json_schema_text() -> SharedText {
    static SCHEMA_JSON: OnceLock<SharedText> = OnceLock::new();
    SCHEMA_JSON
        .get_or_init(|| {
            Arc::from(
                serde_json::to_string(shared_context_json_schema())
                    .expect("shared-context schema should serialize as JSON"),
            )
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;
    use std::sync::Arc;

    fn worker() -> WorkerDescriptor {
        WorkerDescriptor {
            id: WorkerId::from_u128(2),
            label: WorkerLabel::new("implementer"),
            driver: WorkerDriver::Structured {
                provider: WorkerProvider::Hyperlattice,
                account: None,
                provider_wide_account: false,
                model: Some(Arc::from("devin")),
                effort: None,
                clear_model: false,
                clear_effort: false,
                session_id: Some(SessionId::from_u128(3)),
            },
            owns: vec![Arc::from("crates/core/**")],
            worktree: Some(PathBuf::from("/tmp/worktree")),
            branch: Some(Arc::from("orchestration-schema")),
            placement: None,
        }
    }

    #[test]
    fn status_and_driver_helpers_match_control_plane_slugs() {
        assert_eq!(
            WorkerStatus::WaitingForApproval.to_string(),
            "waiting_for_approval"
        );
        assert!(WorkerStatus::Done.terminal());
        assert!(!WorkerStatus::Running.terminal());
        assert_eq!(worker().driver.kind(), "structured");

        let pty = WorkerDriver::PtyMux {
            server: None,
            session: Some(Arc::from("build")),
            pane: None,
            command: vec![Arc::from("cargo"), Arc::from("test")],
        };
        let json = serde_json::to_string(&pty).unwrap();
        assert!(json.contains("\"kind\":\"pty\""));
        assert!(json.contains("\"command\":[\"cargo\",\"test\"]"));
        assert_eq!(serde_json::from_str::<WorkerDriver>(&json).unwrap(), pty);
        assert_eq!(WorkerProvider::Hyperlattice.to_string(), "hyperlattice");
        assert_eq!(
            "claude".parse::<WorkerProvider>().unwrap(),
            WorkerProvider::Claude
        );
        assert_eq!(CloudProvider::Devin.to_string(), "devin");
        assert_eq!(
            "devin".parse::<CloudProvider>().unwrap(),
            CloudProvider::Devin
        );
        assert_eq!(
            WorkerProvider::Codex.parse_account_slot("alt"),
            Some(AccountSlot::CodexAlt)
        );
        assert_eq!(
            WorkerProvider::Devin.parse_account_slot("devin-main"),
            Some(AccountSlot::DevinMain)
        );
        assert_eq!(WorkerProvider::Claude.parse_account_slot("alt"), None);
        assert_eq!(
            WorkerProvider::Hyperlattice.parse_account_slot("main"),
            None
        );
        assert_eq!(
            WorkerProvider::Hyperlattice.parse_account_slot("cursor-main"),
            Some(AccountSlot::CursorMain)
        );
    }

    #[test]
    fn context_update_types_use_canonical_wire_slugs() {
        let run = OrchestrationRunId::from_u128(1);
        let scope = ContextScope::Run(run);
        assert_eq!(scope.to_string(), format!("run:{run}"));
        assert_eq!(scope.to_string().parse::<ContextScope>().unwrap(), scope);
        assert_eq!(ContextUpdateKind::RunCreated.to_string(), "run_created");
        assert_eq!(
            "ownership".parse::<ContextUpdateKind>().unwrap(),
            ContextUpdateKind::Ownership
        );
        assert_eq!(VerificationStatus::Blocked.to_string(), "blocked");
        assert_eq!(
            "failed".parse::<VerificationStatus>().unwrap(),
            VerificationStatus::Failed
        );

        let update = ContextUpdate {
            sequence: 7,
            scope,
            kind: ContextUpdateKind::Entry,
            subject: Some(Arc::from("verification")),
            worker: Some(WorkerId::from_u128(2)),
            updated_at: DateTime::parse_from_rfc3339("2026-12-07T03:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        };
        let json = serde_json::to_string(&update).unwrap();
        assert!(json.contains("\"kind\":\"entry\""));
        assert_eq!(
            serde_json::from_str::<ContextUpdate>(&json).unwrap(),
            update
        );
    }

    #[test]
    fn worker_label_clones_share_text_allocation() {
        let label = WorkerLabel::new("worker-with-a-long-shared-label");
        let cloned = label.clone();
        assert!(Arc::ptr_eq(&label.0, &cloned.0));
    }

    #[test]
    fn event_handles_and_kind_layout_stay_compact() {
        assert!(size_of::<OrchestrationEvent>() <= 16);
        assert!(size_of::<OrchestrationEventKind>() <= 96);
    }

    #[test]
    fn event_clones_share_the_same_allocation() {
        let event = OrchestrationEvent::worker_output_delta(
            OrchestrationRunId::from_u128(1),
            WorkerId::from_u128(2),
            Arc::from("shared output"),
            Utc::now(),
        );
        let cloned = event.clone();
        assert!(Arc::ptr_eq(&event.0, &cloned.0));
    }

    #[test]
    fn event_json_round_trips() {
        let event = OrchestrationEvent::worker_spawned(
            OrchestrationRunId::from_u128(1),
            worker(),
            DateTime::parse_from_rfc3339("2026-12-07T03:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        let json = serde_json::to_string(&event).unwrap();
        let cached = event.serialized_json();
        assert_eq!(cached.as_ref(), json);
        assert!(Arc::ptr_eq(&cached, &event.clone().serialized_json()));
        let decoded: OrchestrationEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, event);
        assert!(json.contains("\"kind\":\"worker_spawned\""));

        let failed = OrchestrationEvent::worker_completed_with_error(
            OrchestrationRunId::from_u128(1),
            WorkerId::from_u128(2),
            None,
            Some(Arc::from("provider authentication failed")),
            Utc::now(),
        );
        let failed_json = serde_json::to_string(&failed).unwrap();
        assert!(failed_json.contains("provider authentication failed"));
        assert_eq!(
            serde_json::from_str::<OrchestrationEvent>(&failed_json).unwrap(),
            failed
        );
    }

    #[test]
    fn shared_context_lookup_and_json_round_trip() {
        let worker_id = WorkerId::from_u128(2);
        let context = SharedContext {
            run: Some(OrchestrationRunId::from_u128(1)),
            entries: vec![ContextEntry {
                key: Arc::from("verification"),
                value: Arc::from("cargo test --workspace"),
                author_worker: Some(worker_id),
                version: 1,
                updated_at: Utc::now(),
            }],
            handoffs: vec![HandoffRecord {
                worker: worker_id,
                summary: Arc::from("schema implemented"),
                changed_files: vec![PathBuf::from("crates/core/src/orchestration.rs")],
                branch: None,
                verification_status: VerificationStatus::Ok,
                open_questions: Vec::new(),
                updated_at: Utc::now(),
            }],
            ..SharedContext::default()
        };
        assert_eq!(context.entry("verification").unwrap().version, 1);
        assert_eq!(
            context.handoff(worker_id).unwrap().verification_status,
            VerificationStatus::Ok
        );
        let json = serde_json::to_string(&context).unwrap();
        let decoded: SharedContext = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, context);
    }

    #[test]
    fn context_snapshot_clones_share_the_same_allocation() {
        let context = SharedContext {
            entries: vec![ContextEntry {
                key: Arc::from("decision"),
                value: Arc::from("use compact schema"),
                author_worker: None,
                version: 7,
                updated_at: Utc::now(),
            }],
            ..SharedContext::default()
        };
        let snapshot = context.into_snapshot();
        let cloned = snapshot.clone();
        assert!(Arc::ptr_eq(&snapshot.0, &cloned.0));
        assert!(size_of::<SharedContextSnapshot>() <= 16);
        assert_eq!(snapshot.entry("decision").unwrap().version, 7);
    }

    #[test]
    fn context_snapshot_indexes_unsorted_lookups() {
        let now = Utc::now();
        let worker_a = WorkerId::from_u128(20);
        let worker_b = WorkerId::from_u128(10);
        let context = SharedContext {
            entries: ["zeta", "alpha", "middle"]
                .into_iter()
                .enumerate()
                .map(|(index, key)| ContextEntry {
                    key: Arc::from(key),
                    value: Arc::from(format!("value-{index}")),
                    author_worker: None,
                    version: index as u64,
                    updated_at: now,
                })
                .collect(),
            handoffs: [worker_a, worker_b]
                .into_iter()
                .map(|worker| HandoffRecord {
                    worker,
                    summary: Arc::from("summary"),
                    changed_files: Vec::new(),
                    branch: None,
                    verification_status: VerificationStatus::Unknown,
                    open_questions: Vec::new(),
                    updated_at: now,
                })
                .collect(),
            ownership: [worker_a, worker_b]
                .into_iter()
                .map(|worker| OwnershipRecord {
                    worker,
                    label: WorkerLabel::new(format!("worker-{worker}")),
                    worktree: PathBuf::new(),
                    branch: None,
                    globs: Vec::new(),
                })
                .collect(),
            ..SharedContext::default()
        };
        let snapshot = context.into_snapshot();
        assert_eq!(snapshot.entry("alpha").unwrap().value.as_ref(), "value-1");
        assert_eq!(snapshot.entry("zeta").unwrap().value.as_ref(), "value-0");
        assert!(snapshot.entry("missing").is_none());
        assert_eq!(snapshot.handoff(worker_b).unwrap().worker, worker_b);
        assert_eq!(snapshot.ownership(worker_a).unwrap().worker, worker_a);
    }

    #[test]
    fn context_snapshot_duplicate_lookups_match_direct_context_order() {
        let now = Utc::now();
        let worker = WorkerId::from_u128(10);
        let entry = |version| ContextEntry {
            key: Arc::from("decision"),
            value: Arc::from(format!("value-{version}")),
            author_worker: None,
            version,
            updated_at: now,
        };
        let handoff = |summary: &str| HandoffRecord {
            worker,
            summary: Arc::from(summary),
            changed_files: Vec::new(),
            branch: None,
            verification_status: VerificationStatus::Unknown,
            open_questions: Vec::new(),
            updated_at: now,
        };
        let ownership = |label: &str| OwnershipRecord {
            worker,
            label: WorkerLabel::new(label),
            worktree: PathBuf::new(),
            branch: None,
            globs: Vec::new(),
        };
        let context = SharedContext {
            entries: vec![entry(7), entry(8)],
            handoffs: vec![handoff("first"), handoff("second")],
            ownership: vec![ownership("first"), ownership("second")],
            ..SharedContext::default()
        };
        let snapshot = context.clone().into_snapshot();
        assert_eq!(
            snapshot.entry("decision").unwrap().version,
            context.entry("decision").unwrap().version
        );
        assert_eq!(
            snapshot.handoff(worker).unwrap().summary,
            context.handoff(worker).unwrap().summary
        );
        assert_eq!(
            snapshot.ownership(worker).unwrap().label,
            context.ownership(worker).unwrap().label
        );
    }

    #[test]
    fn context_snapshot_json_round_trips_as_context() {
        let snapshot = SharedContext {
            run: Some(OrchestrationRunId::from_u128(1)),
            ..SharedContext::default()
        }
        .into_snapshot();
        let json = serde_json::to_string(&snapshot).unwrap();
        let cached = snapshot.serialized_json();
        assert_eq!(cached.as_ref(), json);
        assert!(Arc::ptr_eq(&cached, &snapshot.clone().serialized_json()));
        let decoded: SharedContextSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn json_schemas_are_exported() {
        let event_schema = serde_json::to_value(orchestration_event_json_schema()).unwrap();
        let context_schema = serde_json::to_value(shared_context_json_schema()).unwrap();
        assert!(event_schema.to_string().contains("worker_output_delta"));
        assert!(context_schema.to_string().contains("HandoffRecord"));
        assert!(std::ptr::eq(
            orchestration_event_json_schema(),
            orchestration_event_json_schema()
        ));
        assert!(std::ptr::eq(
            shared_context_json_schema(),
            shared_context_json_schema()
        ));
        let event_json = orchestration_event_json_schema_text();
        let context_json = shared_context_json_schema_text();
        assert!(event_json.contains("worker_output_delta"));
        assert!(context_json.contains("HandoffRecord"));
        let update_json = context_update_json_schema_text();
        assert!(update_json.contains("run_created"));
        assert!(Arc::ptr_eq(
            &update_json,
            &context_update_json_schema_text()
        ));
        assert!(Arc::ptr_eq(
            &event_json,
            &orchestration_event_json_schema_text()
        ));
        assert!(Arc::ptr_eq(
            &context_json,
            &shared_context_json_schema_text()
        ));
    }
}

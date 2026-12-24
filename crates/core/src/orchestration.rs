use crate::ids::{OrchestrationRunId, ProjectId, WorkerId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

/// Immutable text shared across orchestration fan-out paths without copying.
pub type SharedText = Arc<str>;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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

/// Run- or project-scoped namespace for shared context records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    pub key: SharedText,
    pub value: SharedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntrySummary {
    pub key: SharedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_worker: Option<WorkerId>,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[cfg(test)]
mod tests {
    use super::*;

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
}

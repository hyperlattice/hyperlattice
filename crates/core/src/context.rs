use crate::ids::{OrchestrationRunId, ProjectId, WorkerLabel};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ContextScope {
    Run(OrchestrationRunId),
    Project(ProjectId),
}

impl ContextScope {
    pub fn storage_key(self) -> String {
        match self {
            Self::Run(run) => format!("run:{run}"),
            Self::Project(project) => format!("project:{project}"),
        }
    }
}

impl std::fmt::Display for ContextScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.storage_key())
    }
}

impl FromStr for ContextScope {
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunBrief {
    pub goal: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    pub verification_commands: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextEntry {
    pub key: String,
    pub value: String,
    pub author_worker: Option<WorkerLabel>,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Ok,
    Blocked,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub worker: WorkerLabel,
    pub summary: String,
    #[serde(default)]
    pub changed_files: Vec<PathBuf>,
    pub branch: Option<String>,
    pub verification_status: VerificationStatus,
    #[serde(default)]
    pub open_questions: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipRecord {
    pub worker: WorkerLabel,
    pub worktree_path: Option<PathBuf>,
    pub branch: Option<String>,
    #[serde(default)]
    pub owned_globs: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUpdateKind {
    Brief,
    Entry,
    Handoff,
    Ownership,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUpdated {
    pub sequence: u64,
    pub scope: ContextScope,
    pub kind: ContextUpdateKind,
    pub key: Option<String>,
    pub worker: Option<WorkerLabel>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedContext {
    pub brief: Option<RunBrief>,
    #[serde(default)]
    pub entries: Vec<ContextEntry>,
    #[serde(default)]
    pub handoffs: Vec<HandoffRecord>,
    #[serde(default)]
    pub ownership: Vec<OwnershipRecord>,
}

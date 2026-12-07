use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OrchestrationRunId(pub Uuid);

impl OrchestrationRunId {
    pub fn random() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for OrchestrationRunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::str::FromStr for OrchestrationRunId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.parse().map(Self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunBrief {
    pub goal: String,
    #[serde(default)]
    pub constraints: String,
    #[serde(default)]
    pub verification_commands: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

impl RunBrief {
    pub fn new(goal: impl Into<String>, updated_at: DateTime<Utc>) -> Self {
        Self {
            goal: goal.into(),
            constraints: String::new(),
            verification_commands: Vec::new(),
            updated_at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedContextEntry {
    pub key: String,
    pub value: String,
    pub author_worker: Option<String>,
    pub version: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedContextEntrySummary {
    pub key: String,
    pub value_preview: String,
    pub author_worker: Option<String>,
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

impl fmt::Display for VerificationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ok => "ok",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        })
    }
}

impl std::str::FromStr for VerificationStatus {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "ok" => Ok(Self::Ok),
            "blocked" => Ok(Self::Blocked),
            "failed" => Ok(Self::Failed),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub worker: String,
    pub summary: String,
    pub changed_files: Vec<String>,
    pub branch: Option<String>,
    pub verification_status: VerificationStatus,
    pub open_questions: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipRecord {
    pub worker: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub globs: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipSummary {
    pub worker: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub globs_preview: Vec<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextUpdateKind {
    RunCreated,
    Brief,
    Entry,
    Handoff,
    Ownership,
}

impl fmt::Display for ContextUpdateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::RunCreated => "run_created",
            Self::Brief => "brief",
            Self::Entry => "entry",
            Self::Handoff => "handoff",
            Self::Ownership => "ownership",
        })
    }
}

impl std::str::FromStr for ContextUpdateKind {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "run_created" => Ok(Self::RunCreated),
            "brief" => Ok(Self::Brief),
            "entry" => Ok(Self::Entry),
            "handoff" => Ok(Self::Handoff),
            "ownership" => Ok(Self::Ownership),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUpdate {
    pub sequence: u64,
    pub run: OrchestrationRunId,
    pub kind: ContextUpdateKind,
    pub subject: Option<String>,
    pub worker: Option<String>,
    pub updated_at: DateTime<Utc>,
}

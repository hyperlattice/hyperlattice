use crate::ids::{AccountId, ProjectId, SessionId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub root: PathBuf,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: SessionId,
    pub account: AccountId,
    pub project: ProjectId,
    pub title: String,
    pub cwd: PathBuf,
    pub branch: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub archived: bool,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub parent: Option<SessionId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionStatus {
    #[default]
    Idle,
    Running,
    WaitingPermission,
    Failed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfig {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub permission: Option<String>,
    #[serde(default)]
    pub fast: bool,
    #[serde(default)]
    pub usage_resume_reset: Option<DateTime<Utc>>,
}

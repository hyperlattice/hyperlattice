use crate::account::Account;
use crate::agent::AgentEvent;
use crate::capabilities::Capabilities;
use crate::ids::{AccountId, ProjectId, RequestId, SessionId};
use crate::session::{Project, SessionConfig, SessionMeta, SessionStatus};
use crate::usage::UsageState;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
    RenameSession {
        session: SessionId,
        title: String,
    },
    ArchiveSession {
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
    CancelTurn {
        session: SessionId,
    },
    RespondPermission {
        session: SessionId,
        request: RequestId,
        option: String,
    },
    SetSessionConfig {
        session: SessionId,
        setting: SessionSetting,
    },
    RefreshUsage {
        account: Option<AccountId>,
    },
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionSetting {
    Model(String),
    Effort(String),
    Mode(String),
    Permission(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Attachment {
    Image { mime: String, data: Vec<u8> },
    File(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EngineEvent {
    Snapshot(Snapshot),
    AccountUpserted(Account),
    AccountRemoved(AccountId),
    ProjectUpserted(Project),
    ProjectRemoved(ProjectId),
    SessionUpserted(SessionMeta),
    SessionRemoved(SessionId),
    SessionStatus {
        session: SessionId,
        status: SessionStatus,
    },
    SessionConfig {
        session: SessionId,
        config: SessionConfig,
    },
    Capabilities {
        account: AccountId,
        capabilities: Capabilities,
    },
    History {
        session: SessionId,
        events: Vec<AgentEvent>,
    },
    Agent {
        session: SessionId,
        event: AgentEvent,
    },
    Usage {
        account: AccountId,
        state: UsageState,
    },
    Notice(Notice),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub projects: Vec<Project>,
    pub sessions: Vec<SessionMeta>,
    pub usage: Vec<(AccountId, UsageState)>,
    pub capabilities: Vec<(AccountId, Capabilities)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub level: NoticeLevel,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NoticeLevel {
    Info,
    Success,
    Warning,
    Error,
}

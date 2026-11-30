use crate::account::{Account, LoginMethod};
use crate::agent::{
    AgentEvent, McpServerStatus, PlanDecision, RevertScope, ReviewTarget, TokenUsage,
};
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
    CreateWorktreeSession {
        account: AccountId,
        project: ProjectId,
        branch: Option<String>,
    },
    ForkSession {
        session: SessionId,
        at_turn: Option<usize>,
    },
    RevertSession {
        session: SessionId,
        turn: usize,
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
        answers: Vec<(String, String)>,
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
    RefreshMcp {
        account: Option<AccountId>,
    },
    ReconnectMcp {
        account: AccountId,
        server: String,
    },
    SignIn {
        account: AccountId,
        method: LoginMethod,
        value: Option<String>,
    },
    LoadHistory {
        session: SessionId,
    },
    OpenInCli {
        session: SessionId,
    },
    LaunchEnded {
        id: u64,
        success: bool,
    },
    Shutdown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeLaunch {
    pub id: u64,
    pub title: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionSetting {
    Model(String),
    Effort(String),
    Mode(String),
    Permission(String),
    Fast(bool),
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
    Notice(Notice),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub projects: Vec<Project>,
    pub sessions: Vec<SessionMeta>,
    pub usage: Vec<(AccountId, UsageState)>,
    pub capabilities: Vec<(AccountId, Capabilities)>,
    #[serde(default)]
    pub workspace: Option<ProjectId>,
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

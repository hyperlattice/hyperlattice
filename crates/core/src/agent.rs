use crate::ids::{RequestId, ToolCallId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentEvent {
    UserMessage(String),
    TextItemStarted,
    TextDelta(String),
    ThoughtDelta(String),
    ToolCall(ToolCall),
    ToolUpdate(ToolUpdate),
    Diff(FileDiff),
    Plan(Vec<PlanItem>),
    PlanProposal(PlanProposal),
    PermissionRequest {
        id: RequestId,
        tool_call: Option<ToolCallId>,
        title: String,
        options: Vec<PermissionOption>,
    },
    PermissionResolved {
        id: RequestId,
        option: String,
    },
    QuestionRequest {
        id: RequestId,
        title: String,
        questions: Vec<AgentQuestion>,
    },
    SubagentUpdate(SubagentInfo),
    ReviewResult(ReviewResult),
    Compacted {
        summary: String,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
    },
    ShellOutput {
        command: String,
        output: String,
        exit_code: Option<i32>,
        #[serde(default)]
        local_only: bool,
        #[serde(default)]
        verification: bool,
    },
    StatusNote(String),
    TurnEnded(StopReason),
    Error(ProviderError),
}

impl AgentEvent {
    pub fn search_text(&self) -> String {
        let mut out = String::new();
        match self {
            Self::UserMessage(text)
            | Self::TextDelta(text)
            | Self::ThoughtDelta(text)
            | Self::StatusNote(text) => push_search_text(&mut out, text),
            Self::ToolCall(call) => {
                push_search_text(&mut out, &call.title);
                content_search_text(&mut out, &call.content);
            }
            Self::ToolUpdate(update) => {
                if let Some(title) = &update.title {
                    push_search_text(&mut out, title);
                }
                if let Some(content) = &update.content {
                    content_search_text(&mut out, content);
                }
            }
            Self::Diff(diff) => diff_search_text(&mut out, diff),
            Self::Plan(items) => {
                for item in items {
                    push_search_text(&mut out, &item.content);
                }
            }
            Self::PlanProposal(proposal) => {
                push_search_text(&mut out, &proposal.title);
                push_search_text(&mut out, &proposal.summary);
                for step in &proposal.steps {
                    push_search_text(&mut out, &step.content);
                }
            }
            Self::PermissionRequest { title, options, .. } => {
                push_search_text(&mut out, title);
                for option in options {
                    push_search_text(&mut out, &option.id);
                    push_search_text(&mut out, &option.label);
                }
            }
            Self::PermissionResolved { option, .. } => push_search_text(&mut out, option),
            Self::QuestionRequest {
                title, questions, ..
            } => {
                push_search_text(&mut out, title);
                for question in questions {
                    push_search_text(&mut out, &question.header);
                    push_search_text(&mut out, &question.question);
                    for option in &question.options {
                        push_search_text(&mut out, &option.label);
                        push_search_text(&mut out, &option.description);
                    }
                }
            }
            Self::SubagentUpdate(info) => {
                push_search_text(&mut out, &info.id);
                push_search_text(&mut out, &info.title);
                push_search_text(&mut out, &info.kind);
                push_search_text(&mut out, &info.summary);
            }
            Self::ReviewResult(result) => {
                push_search_text(&mut out, &result.overall_correctness);
                push_search_text(&mut out, &result.overall_explanation);
                for finding in &result.findings {
                    push_search_text(&mut out, &finding.title);
                    push_search_text(&mut out, &finding.body);
                    push_search_text(&mut out, &finding.path.display().to_string());
                }
            }
            Self::Compacted { summary, .. } => push_search_text(&mut out, summary),
            Self::ShellOutput {
                command, output, ..
            } => {
                push_search_text(&mut out, command);
                push_search_text(&mut out, output);
            }
            Self::Error(error) => push_search_text(&mut out, &error.message),
            Self::TextItemStarted | Self::TurnEnded(_) => {}
        }
        out
    }

    pub fn matches_search(&self, query: &str) -> bool {
        self.search_text()
            .to_lowercase()
            .contains(&query.to_lowercase())
    }
}

fn push_search_text(out: &mut String, text: &str) {
    out.push_str(text);
    out.push('\n');
}

fn diff_search_text(out: &mut String, diff: &FileDiff) {
    push_search_text(out, &diff.path.display().to_string());
    if let Some(old) = &diff.old_text {
        push_search_text(out, old);
    }
    push_search_text(out, &diff.new_text);
}

fn content_search_text(out: &mut String, content: &[ToolContent]) {
    for content in content {
        match content {
            ToolContent::Text(text) => push_search_text(out, text),
            ToolContent::Diff(diff) => diff_search_text(out, diff),
            ToolContent::Terminal(output) => {
                push_search_text(out, &output.command);
                push_search_text(out, &output.output);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub kind: ToolKind,
    pub title: String,
    pub status: ToolStatus,
    pub content: Vec<ToolContent>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolUpdate {
    pub id: ToolCallId,
    pub status: Option<ToolStatus>,
    pub title: Option<String>,
    pub content: Option<Vec<ToolContent>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolContent {
    Text(String),
    Diff(Box<FileDiff>),
    Terminal(Box<TerminalOutput>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalOutput {
    pub command: String,
    pub output: String,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: PathBuf,
    pub old_text: Option<String>,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanItem {
    pub content: String,
    pub status: PlanStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionOption {
    pub id: String,
    pub label: String,
    pub kind: PermissionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    Refusal,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderError {
    pub message: String,
    pub retryable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentQuestion {
    pub header: String,
    pub question: String,
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanProposal {
    pub id: RequestId,
    pub title: String,
    pub summary: String,
    pub steps: Vec<PlanItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanDecision {
    Approve,
    ApproveAutoAccept,
    Revise(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentInfo {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: ToolStatus,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub context_window: u64,
    pub cost_usd: Option<f64>,
}

impl TokenUsage {
    pub fn context_used(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.output_tokens)
    }

    pub fn context_pct(&self) -> Option<f32> {
        (self.context_window > 0)
            .then(|| (self.context_used() as f64 / self.context_window as f64 * 100.0) as f32)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub transport: String,
    pub state: McpState,
    pub tools: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum McpState {
    Connected,
    Disconnected,
    NeedsAuth,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RevertScope {
    ConversationAndCode,
    ConversationOnly,
    CodeOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub title: String,
    pub body: String,
    pub priority: u8,
    pub confidence_pct: Option<u8>,
    pub path: PathBuf,
    pub line_start: u32,
    pub line_end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewResult {
    pub findings: Vec<ReviewFinding>,
    pub overall_correctness: String,
    pub overall_explanation: String,
    pub overall_confidence_pct: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReviewTarget {
    Uncommitted,
    BaseBranch(String),
    Commit(String),
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGoal {
    pub objective: String,
    #[serde(default)]
    pub paused: bool,
}

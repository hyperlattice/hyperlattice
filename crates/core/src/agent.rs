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
        self.search_text_with_case(false)
    }

    pub fn search_text_lowercase(&self) -> String {
        self.search_text_with_case(true)
    }

    fn search_text_with_case(&self, lowercase: bool) -> String {
        let mut out = String::new();
        self.write_search_text_with_case(&mut out, lowercase);
        out
    }

    pub fn write_search_text_lowercase(&self, out: &mut String) {
        self.write_search_text_with_case(out, true);
    }

    fn write_search_text_with_case(&self, out: &mut String, lowercase: bool) {
        match self {
            Self::UserMessage(text)
            | Self::TextDelta(text)
            | Self::ThoughtDelta(text)
            | Self::StatusNote(text) => push_search_text(out, lowercase, text),
            Self::ToolCall(call) => {
                push_search_text(out, lowercase, &call.title);
                content_search_text(out, &call.content, lowercase);
            }
            Self::ToolUpdate(update) => {
                if let Some(title) = &update.title {
                    push_search_text(out, lowercase, title);
                }
                if let Some(content) = &update.content {
                    content_search_text(out, content, lowercase);
                }
            }
            Self::Diff(diff) => diff_search_text(out, diff, lowercase),
            Self::Plan(items) => {
                for item in items {
                    push_search_text(out, lowercase, &item.content);
                }
            }
            Self::PlanProposal(proposal) => {
                push_search_text(out, lowercase, &proposal.title);
                push_search_text(out, lowercase, &proposal.summary);
                for step in &proposal.steps {
                    push_search_text(out, lowercase, &step.content);
                }
            }
            Self::PermissionRequest { title, options, .. } => {
                push_search_text(out, lowercase, title);
                for option in options {
                    push_search_text(out, lowercase, &option.id);
                    push_search_text(out, lowercase, &option.label);
                }
            }
            Self::PermissionResolved { option, .. } => push_search_text(out, lowercase, option),
            Self::QuestionRequest {
                title, questions, ..
            } => {
                push_search_text(out, lowercase, title);
                for question in questions {
                    push_search_text(out, lowercase, &question.header);
                    push_search_text(out, lowercase, &question.question);
                    for option in &question.options {
                        push_search_text(out, lowercase, &option.label);
                        push_search_text(out, lowercase, &option.description);
                    }
                }
            }
            Self::SubagentUpdate(info) => {
                push_search_text(out, lowercase, &info.id);
                push_search_text(out, lowercase, &info.title);
                push_search_text(out, lowercase, &info.kind);
                push_search_text(out, lowercase, &info.summary);
            }
            Self::ReviewResult(result) => {
                push_search_text(out, lowercase, &result.overall_correctness);
                push_search_text(out, lowercase, &result.overall_explanation);
                for finding in &result.findings {
                    push_search_text(out, lowercase, &finding.title);
                    push_search_text(out, lowercase, &finding.body);
                    push_search_text(out, lowercase, &finding.path.display().to_string());
                }
            }
            Self::Compacted { summary, .. } => push_search_text(out, lowercase, summary),
            Self::ShellOutput {
                command, output, ..
            } => {
                push_search_text(out, lowercase, command);
                push_search_text(out, lowercase, output);
            }
            Self::Error(error) => push_search_text(out, lowercase, &error.message),
            Self::TextItemStarted | Self::TurnEnded(_) => {}
        }
    }

    pub fn matches_search(&self, query: &str) -> bool {
        self.search_text_lowercase().contains(&query.to_lowercase())
    }
}

fn push_search_text(out: &mut String, lowercase: bool, text: &str) {
    if lowercase {
        out.push_str(&text.to_lowercase());
    } else {
        out.push_str(text);
    }
    out.push('\n');
}

fn diff_search_text(out: &mut String, diff: &FileDiff, lowercase: bool) {
    push_search_text(out, lowercase, &diff.path.display().to_string());
    if let Some(old) = &diff.old_text {
        push_search_text(out, lowercase, old);
    }
    push_search_text(out, lowercase, &diff.new_text);
}

fn content_search_text(out: &mut String, content: &[ToolContent], lowercase: bool) {
    for content in content {
        match content {
            ToolContent::Text(text) => push_search_text(out, lowercase, text),
            ToolContent::Diff(diff) => diff_search_text(out, diff, lowercase),
            ToolContent::Terminal(output) => {
                push_search_text(out, lowercase, &output.command);
                push_search_text(out, lowercase, &output.output);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowercase_search_text_matches_folding_the_full_text() {
        for event in [
            AgentEvent::UserMessage("ΣΣ and İCASE".into()),
            AgentEvent::TextDelta("ΟΣ ΣΤΟ ΕΥΡΏ".into()),
            AgentEvent::ShellOutput {
                command: "echo ΣΣ".into(),
                output: "line one\nLINE TWO".into(),
                exit_code: Some(0),
                local_only: false,
                verification: false,
            },
        ] {
            assert_eq!(
                event.search_text_lowercase(),
                event.search_text().to_lowercase()
            );
        }
    }
}

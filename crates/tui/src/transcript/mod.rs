mod math;
mod mermaid;
mod render;

use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::keymap::Keymap;
use crate::model::Model;
use crate::picker::{self, Purpose};
use crate::prefs::Prefs;
use crate::theme::{Role, Theme};
use crate::{paths, ui};
use hashbrown::HashMap;
use hl_core::{
    AgentEvent, AgentQuestion, FileDiff, Notice, NoticeLevel, PermissionOption, PlanDecision,
    PlanItem, PlanProposal, ProviderError, RequestId, ReviewResult, SessionStatus, StopReason,
    SubagentInfo, ToolCall, ToolCallId, ToolContent, ToolStatus,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Debug)]
pub struct Transcript {
    pub items: Vec<Item>,
    tool_indices: HashMap<ToolCallId, usize>,
    subagent_indices: HashMap<String, usize>,
    verification_status: Option<bool>,
    generation: u64,
    revision: u64,
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

impl Default for Transcript {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            tool_indices: HashMap::new(),
            subagent_indices: HashMap::new(),
            verification_status: None,
            generation: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            revision: 0,
        }
    }
}

impl PartialEq for Transcript {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    User(String),
    Assistant(String),
    Thought(String),
    Tool(ToolCall),
    Diff(FileDiff),
    Plan(Vec<PlanItem>),
    PlanProposal(PlanProposalItem),
    Permission(PermissionPrompt),
    Question(QuestionPrompt),
    Subagent(SubagentInfo),
    Review(ReviewResult),
    Compacted {
        summary: String,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
    },
    Shell {
        command: String,
        output: String,
        exit_code: Option<i32>,
        local_only: bool,
        verification: bool,
    },
    StatusNote(String),
    Error(ProviderError),
    TurnEnd(StopReason),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionPrompt {
    pub id: RequestId,
    pub tool_call: Option<ToolCallId>,
    pub title: String,
    pub options: Vec<PermissionOption>,
    pub answer: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionPrompt {
    pub id: RequestId,
    pub title: String,
    pub questions: Vec<AgentQuestion>,
    pub answers: Option<Vec<(String, String)>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanProposalItem {
    pub proposal: PlanProposal,
    pub decision: Option<PlanDecision>,
}

fn review_export_text(result: &ReviewResult) -> String {
    let mut out = String::new();
    if !result.overall_correctness.is_empty() {
        out.push_str(&format!("Correctness: {}\n", result.overall_correctness));
    }
    if !result.overall_explanation.is_empty() {
        out.push_str(result.overall_explanation.trim());
        out.push('\n');
    }
    if !out.is_empty() && !result.findings.is_empty() {
        out.push('\n');
    }
    for finding in &result.findings {
        let lines = if finding.line_start == finding.line_end {
            finding.line_start.to_string()
        } else {
            format!("{}-{}", finding.line_start, finding.line_end)
        };
        let confidence = finding.confidence_pct.map_or_else(
            || "confidence unknown".to_owned(),
            |percent| format!("{percent}% confidence"),
        );
        out.push_str(&format!(
            "- [P{} · {}] {} — {}:{}\n",
            finding.priority,
            confidence,
            finding.title,
            finding.path.display(),
            lines
        ));
        for line in finding.body.lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out
}

impl Transcript {
    pub fn apply(&mut self, event: AgentEvent) {
        self.revision += 1;
        match event {
            AgentEvent::UserMessage(text) => self.items.push(Item::User(text)),
            AgentEvent::TextDelta(text) => match self.items.last_mut() {
                Some(Item::Assistant(existing)) => {
                    if existing.is_empty() {
                        *existing = text;
                    } else {
                        existing.push_str(&text);
                    }
                }
                _ => self.items.push(Item::Assistant(text)),
            },
            AgentEvent::ThoughtDelta(text) => match self.items.last_mut() {
                Some(Item::Thought(existing)) => {
                    if existing.is_empty() {
                        *existing = text;
                    } else {
                        existing.push_str(&text);
                    }
                }
                _ => self.items.push(Item::Thought(text)),
            },
            AgentEvent::ToolCall(call) => {
                if let Some(&index) = self.tool_indices.get(&call.id)
                    && let Some(Item::Tool(existing)) = self.items.get_mut(index)
                {
                    *existing = call;
                } else {
                    let index = self.items.len();
                    let id = call.id.clone();
                    self.items.push(Item::Tool(call));
                    self.tool_indices.insert(id, index);
                }
            }
            AgentEvent::ToolUpdate(update) => {
                if let Some(call) = self.tool_mut(&update.id) {
                    if let Some(status) = update.status {
                        call.status = status;
                    }
                    if let Some(title) = update.title {
                        call.title = title;
                    }
                    if let Some(content) = update.content {
                        call.content = content;
                    }
                }
            }
            AgentEvent::Diff(diff) => self.items.push(Item::Diff(diff)),
            AgentEvent::Plan(plan) => {
                let turn_start = self
                    .items
                    .iter()
                    .rposition(|item| matches!(item, Item::User(_)))
                    .map_or(0, |index| index + 1);
                match self.items[turn_start..]
                    .iter_mut()
                    .find(|item| matches!(item, Item::Plan(_)))
                {
                    Some(existing) => *existing = Item::Plan(plan),
                    None => self.items.push(Item::Plan(plan)),
                }
            }
            AgentEvent::PlanProposal(proposal) => {
                self.items.push(Item::PlanProposal(PlanProposalItem {
                    proposal,
                    decision: None,
                }))
            }
            AgentEvent::PermissionRequest {
                id,
                tool_call,
                title,
                options,
            } => self.items.push(Item::Permission(PermissionPrompt {
                id,
                tool_call,
                title,
                options,
                answer: None,
            })),
            AgentEvent::PermissionResolved { id, option } => self.answer_permission(&id, &option),
            AgentEvent::QuestionRequest {
                id,
                title,
                questions,
            } => self.items.push(Item::Question(QuestionPrompt {
                id,
                title,
                questions,
                answers: None,
            })),
            AgentEvent::SubagentUpdate(info) => {
                if let Some(&index) = self.subagent_indices.get(&info.id)
                    && let Some(Item::Subagent(existing)) = self.items.get_mut(index)
                {
                    *existing = info;
                } else {
                    let index = self.items.len();
                    let id = info.id.clone();
                    self.items.push(Item::Subagent(info));
                    self.subagent_indices.insert(id, index);
                }
            }
            AgentEvent::ReviewResult(result) => self.items.push(Item::Review(result)),
            AgentEvent::Compacted {
                summary,
                before_tokens,
                after_tokens,
            } => self.items.push(Item::Compacted {
                summary,
                before_tokens,
                after_tokens,
            }),
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                local_only,
                verification,
            } => {
                if verification {
                    self.verification_status = Some(matches!(exit_code, Some(0)));
                }
                self.items.push(Item::Shell {
                    command,
                    output,
                    exit_code,
                    local_only,
                    verification,
                });
            }
            AgentEvent::StatusNote(note) => self.items.push(Item::StatusNote(note)),
            AgentEvent::TurnEnded(reason) => self.items.push(Item::TurnEnd(reason)),
            AgentEvent::Error(error) => self.items.push(Item::Error(error)),
        }
    }

    pub fn push_user(&mut self, text: &str) {
        self.revision += 1;
        self.items.push(Item::User(text.to_owned()));
    }

    pub(crate) fn user_messages(&self) -> impl Iterator<Item = &str> {
        self.items.iter().rev().filter_map(|item| match item {
            Item::User(text) => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn checkpoints(&self) -> Vec<(usize, &str)> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::User(text) => Some(text.as_str()),
                _ => None,
            })
            .enumerate()
            .collect()
    }

    pub fn truncate_to_turn(&mut self, turn: usize) {
        let mut seen = 0;
        let mut end = self.items.len();
        for (index, item) in self.items.iter().enumerate() {
            if matches!(item, Item::User(_)) {
                if seen == turn {
                    end = index;
                    break;
                }
                seen += 1;
            }
        }
        self.items.truncate(end);
        self.tool_indices.retain(|_, index| *index < end);
        self.subagent_indices.retain(|_, index| *index < end);
        self.verification_status = self.items.iter().rev().find_map(|item| match item {
            Item::Shell {
                exit_code,
                verification: true,
                ..
            } => Some(matches!(exit_code, Some(0))),
            _ => None,
        });
        self.revision += 1;
    }

    pub fn last_assistant_message(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|item| match item {
            Item::Assistant(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn last_code_blocks(&self) -> Vec<(String, String)> {
        let Some(text) = self.last_assistant_message() else {
            return Vec::new();
        };
        let mut blocks = Vec::new();
        let mut inside = false;
        let mut lang = String::new();
        let mut body = String::new();
        for line in text.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("```") {
                if inside {
                    blocks.push((std::mem::take(&mut lang), std::mem::take(&mut body)));
                    inside = false;
                } else {
                    lang = rest.trim().to_owned();
                    body.clear();
                    inside = true;
                }
            } else if inside {
                if !body.is_empty() {
                    body.push('\n');
                }
                body.push_str(line);
            }
        }
        blocks
    }

    pub fn to_html(&self, title: &str) -> String {
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let mut out = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
<style>body{{font-family:ui-sans-serif,system-ui,sans-serif;max-width:860px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}} \
pre{{background:#1b1b1f;padding:0.8rem;border-radius:6px;overflow:auto}} \
.user{{background:#1c2430;padding:0.8rem 1rem;border-radius:8px;margin:1rem 0}} \
.thought{{color:#9aa;font-style:italic}} .tool{{color:#aab;font-size:0.9rem}}</style></head><body><h1>{}</h1>\n",
            escape(title),
            escape(title),
        );
        for item in &self.items {
            match item {
                Item::User(text) => {
                    out.push_str(&format!(
                        "<div class=\"user\"><strong>User</strong><pre>{}</pre></div>\n",
                        escape(text)
                    ));
                }
                Item::Assistant(text) => {
                    out.push_str(&format!(
                        "<div class=\"assistant\"><pre>{}</pre></div>\n",
                        escape(text)
                    ));
                }
                Item::Thought(text) => {
                    out.push_str(&format!(
                        "<p class=\"thought\">Thinking: {}</p>\n",
                        escape(text)
                    ));
                }
                Item::Review(result) => {
                    out.push_str(&format!(
                        "<div class=\"review\"><h2>Review</h2><pre>{}</pre></div>\n",
                        escape(&review_export_text(result))
                    ));
                }
                Item::Tool(call) => {
                    out.push_str(&format!(
                        "<p class=\"tool\">Tool: {} ({:?})</p>\n",
                        escape(&call.title),
                        call.status
                    ));
                }
                Item::Shell {
                    command,
                    output,
                    exit_code,
                    local_only,
                    verification,
                } => {
                    let prefix = if *verification {
                        "verify"
                    } else if *local_only {
                        "!!"
                    } else {
                        "!"
                    };
                    out.push_str(&format!(
                        "<pre>{prefix} {}\n{}\n[exit {:?}]</pre>\n",
                        escape(command),
                        escape(output),
                        exit_code
                    ));
                }
                Item::Compacted { summary, .. } => {
                    out.push_str(&format!(
                        "<hr><p><em>Compacted: {}</em></p><hr>\n",
                        escape(summary)
                    ));
                }
                Item::Error(err) => {
                    out.push_str(&format!(
                        "<p><strong>Error:</strong> {}</p>\n",
                        escape(&err.message)
                    ));
                }
                _ => {}
            }
        }
        out.push_str("</body></html>\n");
        out
    }

    pub fn to_jsonl_with_cwd(&self, title: &str, cwd: Option<&std::path::Path>) -> String {
        let mut lines = Vec::new();
        lines.push(
            serde_json::json!({
                "type": "session",
                "title": title,
                "cwd": cwd.map(|path| path.to_string_lossy()),
            })
            .to_string(),
        );
        for item in &self.items {
            let value = match item {
                Item::User(text) => serde_json::json!({ "role": "user", "text": text }),
                Item::Assistant(text) => serde_json::json!({ "role": "assistant", "text": text }),
                Item::Thought(text) => serde_json::json!({ "role": "thought", "text": text }),
                Item::Review(result) => {
                    serde_json::json!({ "role": "review", "review": result })
                }
                Item::Shell {
                    command,
                    output,
                    exit_code,
                    local_only,
                    verification,
                } => serde_json::json!({
                    "role": "shell",
                    "command": command,
                    "output": output,
                    "exit_code": exit_code,
                    "local_only": local_only,
                    "verification": verification,
                }),
                Item::Compacted {
                    summary,
                    before_tokens,
                    after_tokens,
                } => serde_json::json!({
                    "role": "compacted",
                    "summary": summary,
                    "before_tokens": before_tokens,
                    "after_tokens": after_tokens,
                }),
                Item::StatusNote(note) => serde_json::json!({ "role": "note", "text": note }),
                _ => continue,
            };
            lines.push(value.to_string());
        }
        lines.join("\n") + "\n"
    }

    pub fn from_jsonl(content: &str) -> (Option<String>, Option<PathBuf>, Vec<AgentEvent>) {
        let mut title = None;
        let mut cwd = None;
        let mut events = Vec::new();
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
                continue;
            };
            if value.get("type").and_then(|v| v.as_str()) == Some("session") {
                if let Some(t) = value.get("title").and_then(|v| v.as_str()) {
                    title = Some(t.to_owned());
                }
                if let Some(path) = value.get("cwd").and_then(|v| v.as_str()) {
                    cwd = Some(PathBuf::from(path));
                }
                continue;
            }
            let role = value.get("role").and_then(|v| v.as_str()).or_else(|| {
                value
                    .get("message")
                    .and_then(|m| m.get("role"))
                    .and_then(|v| v.as_str())
            });
            let text = value
                .get("text")
                .and_then(|v| v.as_str())
                .or_else(|| value.get("content").and_then(|v| v.as_str()))
                .or_else(|| {
                    value
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(|v| v.as_str())
                });
            match (role, text) {
                (Some("user"), Some(t)) => events.push(AgentEvent::UserMessage(t.to_owned())),
                (Some("assistant"), Some(t)) => events.push(AgentEvent::TextDelta(t.to_owned())),
                (Some("thought"), Some(t)) => events.push(AgentEvent::ThoughtDelta(t.to_owned())),
                (Some("note"), Some(t)) => events.push(AgentEvent::StatusNote(t.to_owned())),
                (Some("review"), _) => {
                    if let Some(result) = value
                        .get("review")
                        .cloned()
                        .and_then(|review| serde_json::from_value::<ReviewResult>(review).ok())
                    {
                        events.push(AgentEvent::ReviewResult(result));
                    }
                }
                (Some("shell"), _) => {
                    if let Some(cmd) = value.get("command").and_then(|v| v.as_str()) {
                        events.push(AgentEvent::ShellOutput {
                            command: cmd.to_owned(),
                            output: value
                                .get("output")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned(),
                            exit_code: value
                                .get("exit_code")
                                .and_then(|v| v.as_i64())
                                .map(|n| n as i32),
                            local_only: value
                                .get("local_only")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            verification: value
                                .get("verification")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                        });
                    }
                }
                (Some("compacted"), _) => {
                    if let Some(summary) = value.get("summary").and_then(|v| v.as_str()) {
                        events.push(AgentEvent::Compacted {
                            summary: summary.to_owned(),
                            before_tokens: value.get("before_tokens").and_then(|v| v.as_u64()),
                            after_tokens: value.get("after_tokens").and_then(|v| v.as_u64()),
                        });
                    }
                }
                _ => {}
            }
        }
        (title, cwd, events)
    }

    pub fn diffs(&self) -> Vec<&FileDiff> {
        let mut out = Vec::new();
        for item in &self.items {
            match item {
                Item::Diff(diff) => out.push(diff),
                Item::Tool(call) => {
                    for part in &call.content {
                        if let ToolContent::Diff(diff) = part {
                            out.push(diff);
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn latest_review(&self) -> Option<&ReviewResult> {
        self.items.iter().rev().find_map(|item| match item {
            Item::Review(result) => Some(result),
            _ => None,
        })
    }

    pub fn edited_since_last_turn_end(&self) -> bool {
        let mut current_end = false;
        for item in self.items.iter().rev() {
            if matches!(item, Item::TurnEnd(_)) {
                if current_end {
                    break;
                }
                current_end = true;
                continue;
            }
            if !current_end {
                continue;
            }
            let edited = match item {
                Item::Diff(_) => true,
                Item::Tool(call) => {
                    call.status != ToolStatus::Failed
                        && call
                            .content
                            .iter()
                            .any(|part| matches!(part, ToolContent::Diff(_)))
                }
                _ => false,
            };
            if edited {
                return true;
            }
        }
        false
    }

    pub fn latest_verification_status(&self) -> Option<bool> {
        self.verification_status
    }

    pub fn latest_verification_failure(&self) -> Option<(&str, &str)> {
        self.items
            .iter()
            .rev()
            .find(|item| {
                matches!(
                    item,
                    Item::Shell {
                        verification: true,
                        ..
                    }
                )
            })
            .and_then(|item| match item {
                Item::Shell {
                    command,
                    output,
                    exit_code,
                    ..
                } => (!matches!(exit_code, Some(0))).then_some((command.as_str(), output.as_str())),
                _ => None,
            })
    }

    pub fn subagents(&self) -> Vec<&SubagentInfo> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Subagent(info) => Some(info),
                _ => None,
            })
            .collect()
    }

    pub fn to_markdown(&self, title: &str) -> String {
        let mut out = format!("# {title}\n\n");
        for item in &self.items {
            match item {
                Item::User(text) => {
                    out.push_str("## User\n\n");
                    out.push_str(text);
                    out.push_str("\n\n");
                }
                Item::Assistant(text) => {
                    out.push_str("## Assistant\n\n");
                    out.push_str(text);
                    out.push_str("\n\n");
                }
                Item::Thought(text) => {
                    out.push_str("> Thinking: ");
                    out.push_str(text);
                    out.push_str("\n\n");
                }
                Item::Review(result) => {
                    out.push_str("## Review\n\n");
                    out.push_str(&review_export_text(result));
                    out.push('\n');
                }
                Item::Tool(call) => {
                    out.push_str(&format!("- Tool: `{}` ({:?})\n", call.title, call.status));
                }
                Item::Diff(diff) => {
                    out.push_str(&format!("- Diff: `{}`\n", diff.path.display()));
                }
                Item::Shell {
                    command,
                    output,
                    exit_code,
                    ..
                } => {
                    out.push_str(&format!(
                        "```sh\n$ {command}\n{output}\n```\nExit: {:?}\n\n",
                        exit_code
                    ));
                }
                Item::Compacted { summary, .. } => {
                    out.push_str(&format!("---\n*Compacted: {summary}*\n---\n\n"));
                }
                Item::StatusNote(note) => {
                    out.push_str(&format!("*{note}*\n\n"));
                }
                Item::Error(err) => {
                    out.push_str(&format!("**Error:** {}\n\n", err.message));
                }
                _ => {}
            }
        }
        out
    }

    pub fn pending_permission(&self) -> Option<&PermissionPrompt> {
        for item in self.items.iter().rev() {
            match item {
                Item::Permission(prompt) if prompt.answer.is_none() => return Some(prompt),
                Item::Permission(_) | Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn answer_permission(&mut self, request: &RequestId, option: &str) {
        self.revision += 1;
        for item in &mut self.items {
            if let Item::Permission(prompt) = item
                && prompt.id == *request
            {
                prompt.answer = Some(option.to_owned());
            }
        }
    }

    pub fn pending_question(&self) -> Option<&QuestionPrompt> {
        for item in self.items.iter().rev() {
            match item {
                Item::Question(prompt) if prompt.answers.is_none() => return Some(prompt),
                Item::Question(_) | Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn answer_question(&mut self, request: &RequestId, answers: Vec<(String, String)>) {
        self.revision += 1;
        for item in &mut self.items {
            if let Item::Question(prompt) = item
                && prompt.id == *request
            {
                prompt.answers = Some(answers.clone());
            }
        }
    }

    pub fn pending_plan(&self) -> Option<&PlanProposalItem> {
        for item in self.items.iter().rev() {
            match item {
                Item::PlanProposal(proposal) if proposal.decision.is_none() => {
                    return Some(proposal);
                }
                Item::PlanProposal(_) | Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn answer_plan(&mut self, request: &RequestId, decision: PlanDecision) {
        self.revision += 1;
        for item in &mut self.items {
            if let Item::PlanProposal(proposal) = item
                && proposal.proposal.id == *request
            {
                proposal.decision = Some(decision.clone());
            }
        }
    }

    fn tool_mut(&mut self, id: &ToolCallId) -> Option<&mut ToolCall> {
        let index = *self.tool_indices.get(id)?;
        match self.items.get_mut(index) {
            Some(Item::Tool(call)) if call.id == *id => Some(call),
            _ => None,
        }
    }
}

impl Extend<AgentEvent> for Transcript {
    fn extend<T: IntoIterator<Item = AgentEvent>>(&mut self, iter: T) {
        for event in iter {
            self.apply(event);
        }
    }
}

impl FromIterator<AgentEvent> for Transcript {
    fn from_iter<T: IntoIterator<Item = AgentEvent>>(iter: T) -> Self {
        let mut transcript = Self::default();
        transcript.extend(iter);
        transcript
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Fold {
    Group(usize),
    Item(usize),
    Thinking,
}

impl Fold {
    fn encode(self) -> String {
        match self {
            Self::Group(index) => format!("group:{index}"),
            Self::Item(index) => format!("item:{index}"),
            Self::Thinking => "thinking".into(),
        }
    }

    fn parse(text: &str) -> Option<Self> {
        if text == "thinking" {
            return Some(Self::Thinking);
        }
        let (kind, index) = text.split_once(':')?;
        let index = index.parse().ok()?;
        match kind {
            "group" => Some(Self::Group(index)),
            "item" => Some(Self::Item(index)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct SearchState {
    query: String,
    editing: bool,
    current: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct RowsKey {
    session: Option<hl_core::SessionId>,
    generation: u64,
    revision: u64,
    width: u16,
    theme: Theme,
    expanded: HashSet<Fold>,
    verbose: bool,
    show_thinking: bool,
    cleared_from: usize,
}

#[derive(Clone, Debug)]
struct RowsCache {
    key: RowsKey,
    rows: Arc<Vec<render::Row>>,
    stable_items: usize,
    stable_rows: usize,
}

#[derive(Clone, Debug)]
pub(super) struct MarkdownEntry {
    theme: Theme,
    width: u16,
    source: Arc<str>,
    rows: Arc<Vec<render::Row>>,
    stable_len: usize,
    stable_rows: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MarkdownCache {
    entries: HashMap<(u64, usize), MarkdownEntry>,
    order: VecDeque<(u64, usize)>,
    bytes: usize,
}

impl MarkdownCache {
    const LIMIT: usize = 256;
    const BYTE_LIMIT: usize = 4 * 1024 * 1024;

    fn lookup(&mut self, key: (u64, usize), theme: &Theme, width: u16) -> Option<MarkdownEntry> {
        let entry = self
            .entries
            .get(&key)
            .filter(|entry| entry.theme == *theme && entry.width == width)
            .cloned()?;
        self.touch(key);
        Some(entry)
    }

    fn take(&mut self, key: (u64, usize), theme: &Theme, width: u16) -> Option<MarkdownEntry> {
        if !self
            .entries
            .get(&key)
            .is_some_and(|entry| entry.theme == *theme && entry.width == width)
        {
            return None;
        }
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
        let entry = self.entries.remove(&key)?;
        self.bytes = self.bytes.saturating_sub(entry.source.len());
        Some(entry)
    }

    fn insert(&mut self, key: (u64, usize), entry: MarkdownEntry) {
        if let Some(old) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.source.len());
        }
        self.bytes += entry.source.len();
        self.entries.insert(key, entry);
        self.touch(key);
        while self.entries.len() > Self::LIMIT || self.bytes > Self::BYTE_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(entry) = self.entries.remove(&oldest) {
                    self.bytes = self.bytes.saturating_sub(entry.source.len());
                }
            } else {
                self.entries.clear();
                self.bytes = 0;
            }
        }
    }

    fn touch(&mut self, key: (u64, usize)) {
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
        self.order.push_back(key);
    }
}

type MathCache = HashMap<(String, bool), (usize, u64, Option<Arc<Vec<String>>>)>;
type MermaidCache = HashMap<(String, usize), (usize, u64, Option<Arc<Vec<String>>>)>;
type CodeCache =
    HashMap<(String, String, Theme), (usize, u64, Arc<Vec<ratatui::text::Line<'static>>>)>;
type MarkdownBlockCache = HashMap<String, Vec<(Theme, u16, usize, u64, Arc<Vec<render::Row>>)>>;

#[derive(Clone, Debug)]
pub struct State {
    top: Option<usize>,
    rows_cache: RefCell<Option<RowsCache>>,
    pub(super) markdown_cache: RefCell<MarkdownCache>,
    markdown_block_cache: RefCell<MarkdownBlockCache>,
    pub(super) math_cache: RefCell<MathCache>,
    pub(super) mermaid_cache: RefCell<MermaidCache>,
    pub(super) code_cache: RefCell<CodeCache>,
    expanded: HashSet<Fold>,
    selected: Option<Fold>,
    verbose: bool,
    show_thinking: bool,
    raw_output: bool,
    cleared_from: usize,
    search: Option<SearchState>,
    selection: Option<Selection>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Selection {
    anchor: (usize, u16),
    head: (usize, u16),
    dragging: bool,
}

impl Selection {
    fn span(self) -> ((usize, u16), (usize, u16)) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    fn columns(self, row: &render::Row, index: usize) -> Option<(u16, u16)> {
        let (start, end) = self.span();
        if index < start.0 || index > end.0 {
            return None;
        }
        if row.copy.is_some() {
            return Some((0, u16::MAX));
        }
        let from = if index == start.0 { start.1 } else { 0 };
        let to = if index == end.0 {
            end.1.saturating_add(1)
        } else {
            u16::MAX
        };
        Some((from, to))
    }
}

fn selected_text(rows: &Rows, selection: Selection) -> String {
    let (start, end) = selection.span();
    let mut parts: Vec<String> = Vec::new();
    let mut last: Option<&std::sync::Arc<str>> = None;
    for (index, row) in rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
        if let Some(copy) = &row.copy {
            if !last.is_some_and(|last| std::sync::Arc::ptr_eq(last, copy)) {
                parts.push(copy.to_string());
            }
            last = Some(copy);
            continue;
        }
        last = None;
        let Some((from, to)) = selection.columns(row, index) else {
            continue;
        };
        let mut column = 0u16;
        let mut text = String::new();
        for c in row.line.to_string().chars() {
            if (from..to).contains(&column) {
                text.push(c);
            }
            column = column
                .saturating_add(unicode_width::UnicodeWidthChar::width(c).unwrap_or(0) as u16);
        }
        parts.push(text.trim_end().to_owned());
    }
    parts.join("\n")
}

pub fn is_selecting(state: &State) -> bool {
    state.selection.is_some_and(|selection| selection.dragging)
}

impl Default for State {
    fn default() -> Self {
        Self {
            top: None,
            rows_cache: RefCell::new(None),
            markdown_cache: RefCell::new(MarkdownCache::default()),
            markdown_block_cache: RefCell::new(HashMap::new()),
            math_cache: RefCell::new(HashMap::new()),
            mermaid_cache: RefCell::new(HashMap::new()),
            code_cache: RefCell::new(HashMap::new()),
            expanded: HashSet::new(),
            selected: None,
            verbose: false,
            show_thinking: true,
            raw_output: false,
            cleared_from: 0,
            search: None,
            selection: None,
        }
    }
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.verbose = prefs.verbose_transcript;
    state.show_thinking = prefs.show_thinking;
    state.raw_output = prefs.raw_output;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.verbose_transcript = state.verbose;
    prefs.show_thinking = state.show_thinking;
    prefs.raw_output = state.raw_output;
}

pub fn captures_input(state: &State) -> bool {
    state.search.as_ref().is_some_and(|search| search.editing)
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    SessionChanged,
    Follow,
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("transcript.scrollUp", "Transcript: scroll up"),
        ("transcript.scrollDown", "Transcript: scroll down"),
        ("transcript.pageUp", "Transcript: scroll up one page"),
        ("transcript.pageDown", "Transcript: scroll down one page"),
        ("transcript.halfPageUp", "Transcript: scroll up half a page"),
        (
            "transcript.halfPageDown",
            "Transcript: scroll down half a page",
        ),
        ("transcript.lineUp", "Transcript: scroll up one line"),
        ("transcript.lineDown", "Transcript: scroll down one line"),
        (
            "transcript.prevPrompt",
            "Transcript: jump to previous user prompt",
        ),
        (
            "transcript.nextPrompt",
            "Transcript: jump to next user prompt",
        ),
        ("transcript.scrollToTop", "Transcript: scroll to the top"),
        (
            "transcript.scrollToBottom",
            "Transcript: scroll to the bottom",
        ),
        (
            "transcript.clearView",
            "Transcript: clear terminal view (keep chat history)",
        ),
        (
            "transcript.toggleRaw",
            "Transcript: toggle raw plain-text scrollback mode",
        ),
        (
            "transcript.toggle",
            "Transcript: expand or collapse a work row",
        ),
        (
            "transcript.toggleVerbose",
            "Transcript: toggle verbose mode (expand all tools)",
        ),
        (
            "transcript.toggleThinking",
            "Transcript: show or hide thinking blocks",
        ),
        ("transcript.search", "Transcript: search messages"),
        (
            "transcript.copy",
            "Transcript: copy response, code block, or transcript",
        ),
        (
            "transcript.copyLast",
            "Transcript: copy the last assistant response",
        ),
        ("transcript.nextRow", "Transcript: select the next work row"),
        (
            "transcript.prevRow",
            "Transcript: select the previous work row",
        ),
    ]
    .into_iter()
    .map(|(id, title)| CommandSpec::new(id, title))
    .collect()
}

fn command(id: &str) -> Vec<Action> {
    vec![Action::Command(Command::new(id))]
}

fn banner(model: &Model, active: Option<hl_core::SessionId>, keymap: &Keymap) -> render::Banner {
    let key =
        |id: &str, fallback: &str| ui::key_label(keymap, id).unwrap_or_else(|| fallback.into());
    let session = active.and_then(|id| model.session(id));
    let transcript = active.and_then(|id| model.transcripts.get(&id));
    let empty = transcript.is_none_or(|transcript| transcript.items.is_empty());
    let mut facts = Vec::new();
    let mut tips = Vec::new();
    match session {
        Some(session) => {
            let account = model.account(session.account);
            let name = account.map_or_else(|| "Unknown account".into(), |a| a.display_name());
            let identity = account
                .and_then(|account| account.identity.as_ref())
                .map(|identity| match &identity.plan {
                    Some(plan) => format!("  ·  {}  ·  {plan}", identity.email),
                    None => format!("  ·  {}", identity.email),
                })
                .unwrap_or_default();
            facts.push(("", format!("{name}{identity}")));
            facts.push(("", paths::display(&session.cwd)));
            if let Some(goal) = model.goals.get(&session.id) {
                let text = if goal.paused {
                    format!("(paused) {}", goal.objective)
                } else {
                    goal.objective.clone()
                };
                facts.push(("goal", text));
            }
            if empty {
                tips.push(format!(
                    "{} new chat  ·  {} search  ·  {} chats  ·  @ mention a file",
                    key("session.new", "Ctrl+N"),
                    key("palette.open", "Ctrl+P"),
                    key("sidebar.toggle", "Ctrl+B"),
                ));
            }
        }
        None => {
            if let Some(project) = model.workspace.and_then(|id| model.project(id)) {
                facts.push(("", paths::display(&project.root)));
            }
            tips.push(format!(
                "Type below to start a new chat, pick one on the left, or press {} to choose an account",
                key("session.new", "Ctrl+N")
            ));
            tips.push("? shows every shortcut".into());
        }
    }
    render::Banner { facts, tips }
}

fn rendered_rows(
    state: &State,
    transcript: &Transcript,
    active: Option<hl_core::SessionId>,
    theme: &Theme,
    width: u16,
) -> Arc<Vec<render::Row>> {
    if let Some(rows) = state
        .rows_cache
        .borrow()
        .as_ref()
        .filter(|cache| {
            cache.key.session == active
                && cache.key.generation == transcript.generation
                && cache.key.revision == transcript.revision
                && cache.key.width == width
                && cache.key.theme == *theme
                && cache.key.expanded == state.expanded
                && cache.key.verbose == state.verbose
                && cache.key.show_thinking == state.show_thinking
                && cache.key.cleared_from == state.cleared_from
        })
        .map(|cache| Arc::clone(&cache.rows))
    {
        return rows;
    }
    let key = RowsKey {
        session: active,
        generation: transcript.generation,
        revision: transcript.revision,
        width,
        theme: theme.clone(),
        expanded: state.expanded.clone(),
        verbose: state.verbose,
        show_thinking: state.show_thinking,
        cleared_from: state.cleared_from,
    };
    let stable_items = transcript
        .items
        .iter()
        .rposition(|item| matches!(item, Item::TurnEnd(_)))
        .map_or(0, |index| index + 1);
    let previous = state.rows_cache.borrow_mut().take();
    let mut start_item = 0;
    let mut initial = Vec::new();
    if let Some(cache) = previous.filter(|cache| {
        cache.key.session == key.session
            && cache.key.generation == key.generation
            && cache.key.width == key.width
            && cache.key.theme == key.theme
            && cache.key.expanded == key.expanded
            && cache.key.verbose == key.verbose
            && cache.key.show_thinking == key.show_thinking
            && cache.key.cleared_from == key.cleared_from
            && cache.stable_items <= stable_items
    }) {
        start_item = cache.stable_items;
        initial = match Arc::try_unwrap(cache.rows) {
            Ok(mut rows) => {
                rows.truncate(cache.stable_rows);
                rows
            }
            Err(rows) => rows.iter().take(cache.stable_rows).cloned().collect(),
        };
    }
    let (rendered, stable_rows) = render::rows(
        state,
        transcript,
        theme,
        width,
        start_item,
        initial,
        stable_items,
    );
    let rows = Arc::new(rendered);
    *state.rows_cache.borrow_mut() = Some(RowsCache {
        key,
        rows: Arc::clone(&rows),
        stable_items,
        stable_rows,
    });
    rows
}

struct Rows {
    prefix: Vec<render::Row>,
    middle: Arc<Vec<render::Row>>,
    suffix: Vec<render::Row>,
}

impl Rows {
    fn len(&self) -> usize {
        self.prefix.len() + self.middle.len() + self.suffix.len()
    }

    fn iter(&self) -> impl Iterator<Item = &render::Row> {
        self.prefix
            .iter()
            .chain(self.middle.iter())
            .chain(self.suffix.iter())
    }

    fn get(&self, index: usize) -> Option<&render::Row> {
        if index < self.prefix.len() {
            return self.prefix.get(index);
        }
        let index = index - self.prefix.len();
        if index < self.middle.len() {
            return self.middle.get(index);
        }
        self.suffix.get(index - self.middle.len())
    }
}

fn all_rows(
    state: &State,
    model: &Model,
    active: Option<hl_core::SessionId>,
    keymap: &Keymap,
    theme: &Theme,
    width: u16,
) -> Rows {
    let prefix = if state.cleared_from > 0 {
        Vec::new()
    } else {
        render::banner(&banner(model, active, keymap), theme, width)
    };
    let mut middle = None;
    let mut suffix = Vec::new();
    if let Some(id) = active {
        let transcript = model.transcripts.get(&id);
        if let Some(transcript) = transcript {
            middle = Some(rendered_rows(state, transcript, active, theme, width));
        }
        if model.status_of(id) == SessionStatus::Running {
            let frame = model.now.timestamp_millis().div_euclid(THINKING_FRAME_MS);
            suffix = render::thinking(state, transcript, frame, theme, width);
        }
    }
    Rows {
        prefix,
        middle: middle.unwrap_or_else(|| Arc::new(Vec::new())),
        suffix,
    }
}

pub(crate) const THINKING_FRAME_MS: i64 = 400;

fn top(state: &State, rows: usize, height: u16) -> usize {
    let max = rows.saturating_sub(usize::from(height));
    state.top.unwrap_or(max).min(max)
}

fn scroll(state: &mut State, rows: usize, area: Rect, delta: isize) {
    let limit = rows.saturating_sub(usize::from(area.height));
    let first = top(state, rows, area.height)
        .saturating_add_signed(delta)
        .min(limit);
    state.top = (first < limit).then_some(first);
}

fn work_rows(rows: &Rows) -> Vec<(usize, Fold)> {
    let mut targets = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if let Some(fold) = row.fold
            && targets.last().is_none_or(|&(_, last)| last != fold)
        {
            targets.push((index, fold));
        }
    }
    targets
}

fn search_matches(rows: &Rows, query: &str) -> Vec<usize> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row.line.to_string().to_lowercase().contains(&needle))
        .map(|(index, _)| index)
        .collect()
}

fn jump_to_match(state: &mut State, rows: &Rows, height: u16) {
    let Some(search) = &mut state.search else {
        return;
    };
    let matches = search_matches(rows, &search.query);
    if matches.is_empty() {
        search.current = 0;
        return;
    }
    search.current %= matches.len();
    let row = matches[search.current];
    let target = row.saturating_sub(usize::from(height) / 3);
    let max = rows.len().saturating_sub(usize::from(height));
    state.top = Some(target.min(max));
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::SessionChanged => {
            state.top = None;
            state.expanded.clear();
            state.selected = None;
            state.cleared_from = 0;
            state.search = None;
            state.selection = None;
        }
        Msg::Follow => {
            state.top = None;
            state.selected = None;
        }
        Msg::Key(key) => {
            state.selection = None;
            if let Some(search) = &mut state.search
                && search.editing
            {
                let area = body(cx.layout.transcript, cx.focus, state.raw_output);
                match key.code {
                    KeyCode::Esc => {
                        state.search = None;
                    }
                    KeyCode::Char('g') if key.modifiers == KeyModifiers::CONTROL => {
                        search.current = search.current.saturating_add(1);
                        let rows =
                            all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Char('g')
                        if key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT) =>
                    {
                        let rows =
                            all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                        let count = state
                            .search
                            .as_ref()
                            .map_or(0, |s| search_matches(&rows, &s.query).len());
                        if count > 0
                            && let Some(search) = &mut state.search
                        {
                            search.current = (search.current + count - 1) % count;
                        }
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Enter if key.modifiers == KeyModifiers::SHIFT => {
                        let rows =
                            all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                        let count = state
                            .search
                            .as_ref()
                            .map_or(0, |s| search_matches(&rows, &s.query).len());
                        if count > 0
                            && let Some(search) = &mut state.search
                        {
                            search.current = (search.current + count - 1) % count;
                        }
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Enter => {
                        search.editing = false;
                        let rows =
                            all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Backspace => {
                        search.query.pop();
                        search.current = 0;
                        let rows =
                            all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        search.query.push(c);
                        search.current = 0;
                        let rows =
                            all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    _ => {}
                }
                return Vec::new();
            }
            if state.search.is_some() {
                let area = body(cx.layout.transcript, cx.focus, state.raw_output);
                let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                let is_next = matches!(key.code, KeyCode::Char('n') | KeyCode::Enter if key.modifiers.is_empty())
                    || (key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL);
                let is_prev = key.code == KeyCode::Char('N')
                    || (key.code == KeyCode::Enter && key.modifiers == KeyModifiers::SHIFT)
                    || (key.code == KeyCode::Char('g')
                        && key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT));
                if is_next {
                    if let Some(search) = &mut state.search {
                        search.current = search.current.saturating_add(1);
                    }
                    jump_to_match(state, &rows, area.height);
                    return Vec::new();
                }
                if is_prev {
                    let count = state
                        .search
                        .as_ref()
                        .map_or(0, |s| search_matches(&rows, &s.query).len());
                    if count > 0
                        && let Some(search) = &mut state.search
                    {
                        search.current = (search.current + count - 1) % count;
                    }
                    jump_to_match(state, &rows, area.height);
                    return Vec::new();
                }
                if key.code == KeyCode::Esc {
                    state.search = None;
                    return Vec::new();
                }
            }
            return match key.code {
                KeyCode::Up => command("transcript.scrollUp"),
                KeyCode::Down => command("transcript.scrollDown"),
                KeyCode::PageUp => command("transcript.pageUp"),
                KeyCode::PageDown => command("transcript.pageDown"),
                KeyCode::Home => command("transcript.scrollToTop"),
                KeyCode::End => command("transcript.scrollToBottom"),
                KeyCode::Tab => command("transcript.nextRow"),
                KeyCode::BackTab => command("transcript.prevRow"),
                KeyCode::Char('/') => command("transcript.search"),
                KeyCode::Enter | KeyCode::Char(' ') => command("transcript.toggle"),
                KeyCode::Esc => vec![Action::Focus(Focus::Composer)],
                KeyCode::Char('?') => command("help.open"),
                _ => Vec::new(),
            };
        }
        Msg::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => return command("transcript.scrollUp"),
            MouseEventKind::ScrollDown => return command("transcript.scrollDown"),
            MouseEventKind::Down(MouseButton::Left) => {
                let area = body(cx.layout.transcript, cx.focus, state.raw_output);
                state.selection = None;
                if crate::ui::contains(area, mouse.column, mouse.row) {
                    let rows =
                        all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                    let point = (
                        top(state, rows.len(), area.height) + usize::from(mouse.row - area.y),
                        mouse.column - area.x,
                    );
                    state.selection = Some(Selection {
                        anchor: point,
                        head: point,
                        dragging: true,
                    });
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if is_selecting(state) => {
                let area = body(cx.layout.transcript, cx.focus, state.raw_output);
                let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                if mouse.row < area.y {
                    scroll(state, rows.len(), area, -1);
                } else if mouse.row >= area.bottom() {
                    scroll(state, rows.len(), area, 1);
                }
                let row = mouse.row.clamp(area.y, area.bottom().saturating_sub(1)) - area.y;
                let index = (top(state, rows.len(), area.height) + usize::from(row))
                    .min(rows.len().saturating_sub(1));
                let column = mouse
                    .column
                    .saturating_sub(area.x)
                    .min(area.width.saturating_sub(1));
                if let Some(selection) = &mut state.selection {
                    selection.head = (index, column);
                }
            }
            MouseEventKind::Up(MouseButton::Left) if is_selecting(state) => {
                let Some(mut selection) = state.selection else {
                    return Vec::new();
                };
                selection.dragging = false;
                let area = body(cx.layout.transcript, cx.focus, state.raw_output);
                let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
                if selection.anchor == selection.head {
                    state.selection = None;
                    if let Some(fold) = rows.get(selection.anchor.0).and_then(|row| row.fold) {
                        return vec![Action::Command(Command::with_arg(
                            "transcript.toggle",
                            fold.encode(),
                        ))];
                    }
                    return Vec::new();
                }
                state.selection = Some(selection);
                let text = selected_text(&rows, selection);
                if text.trim().is_empty() {
                    return Vec::new();
                }
                let count = text.chars().count();
                return vec![
                    Action::Effect(Effect::CopyText(text)),
                    Action::Notify(Notice {
                        level: NoticeLevel::Success,
                        text: format!("Copied {count} characters"),
                    }),
                ];
            }
            _ => {}
        },
        Msg::Command(command) => {
            if command.id == "transcript.scrollToBottom" {
                state.top = None;
                state.selected = None;
                return Vec::new();
            }
            if command.id == "transcript.clearView" {
                if let Some(transcript) = cx.active_transcript() {
                    if state.cleared_from == transcript.items.len() && state.cleared_from > 0 {
                        state.cleared_from = 0;
                        state.top = None;
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "Restored full transcript view.".into(),
                        })];
                    }
                    state.cleared_from = transcript.items.len();
                    state.top = None;
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Cleared terminal view (chat history kept; Ctrl+L restores).".into(),
                    })];
                }
                return Vec::new();
            }
            if command.id == "transcript.toggleRaw" {
                let next = match command.arg.as_deref().map(str::trim) {
                    Some("on" | "true" | "1") => true,
                    Some("off" | "false" | "0") => false,
                    _ => !state.raw_output,
                };
                state.raw_output = next;
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: if state.raw_output {
                            "Raw plain-text output mode on (easy terminal selection).".into()
                        } else {
                            "Raw output mode off.".into()
                        },
                    }),
                ];
            }
            if command.id == "transcript.toggleVerbose" {
                state.verbose = !state.verbose;
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: if state.verbose {
                            "Verbose transcript on (all tool outputs expanded).".into()
                        } else {
                            "Verbose transcript off.".into()
                        },
                    }),
                ];
            }
            if command.id == "transcript.toggleThinking" {
                state.show_thinking = !state.show_thinking;
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: if state.show_thinking {
                            "Showing thinking blocks.".into()
                        } else {
                            "Hiding thinking blocks.".into()
                        },
                    }),
                ];
            }
            if command.id == "transcript.search" {
                state.search = Some(SearchState {
                    query: command.arg.unwrap_or_default(),
                    editing: true,
                    current: 0,
                });
                return vec![Action::Focus(Focus::Transcript)];
            }
            if command.id == "transcript.copy" {
                let target = command.target.or(cx.active);
                let Some(transcript) = target.and_then(|id| cx.model.transcripts.get(&id)) else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No active transcript to copy from.".into(),
                    })];
                };
                let blocks = transcript.last_code_blocks();
                let force_pick = command.arg.as_deref() == Some("pick");
                let force_last = command.arg.as_deref() == Some("last");
                if !force_last && (force_pick || !blocks.is_empty()) {
                    let mut items = Vec::new();
                    if let Some(last) = transcript.last_assistant_message() {
                        let preview: String = last
                            .lines()
                            .next()
                            .unwrap_or(last)
                            .chars()
                            .take(48)
                            .collect();
                        items.push(
                            picker::Item::new(last.to_owned(), "Last assistant response")
                                .detail(preview),
                        );
                    }
                    for (index, (lang, code)) in blocks.into_iter().enumerate() {
                        let label = if lang.is_empty() {
                            format!("Code block {}", index + 1)
                        } else {
                            format!("Code block {} ({lang})", index + 1)
                        };
                        let preview: String = code
                            .lines()
                            .next()
                            .unwrap_or(&code)
                            .chars()
                            .take(48)
                            .collect();
                        items.push(picker::Item::new(code, label).detail(preview));
                    }
                    let title = target
                        .and_then(|id| cx.model.session(id))
                        .map_or("Transcript", |meta| meta.title.as_str());
                    items.push(
                        picker::Item::new(
                            transcript.to_markdown(title),
                            "Full transcript (Markdown)",
                        )
                        .detail(format!("{} items", transcript.items.len())),
                    );
                    if !items.is_empty() {
                        return vec![Action::OpenPicker(picker::Spec {
                            title: "Copy from transcript".into(),
                            kind: picker::Kind::List(items),
                            purpose: Purpose::CopyChoice,
                        })];
                    }
                }
                let mut copy_last = Command::new("transcript.copyLast");
                copy_last.target = target;
                return vec![Action::Command(copy_last)];
            }
            if command.id == "transcript.copyLast" {
                let Some(text) = command
                    .target
                    .or(cx.active)
                    .and_then(|id| cx.model.transcripts.get(&id))
                    .and_then(Transcript::last_assistant_message)
                else {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No assistant response to copy yet.".into(),
                    })];
                };
                return vec![
                    Action::Effect(Effect::CopyText(text.to_owned())),
                    Action::Notify(Notice {
                        level: NoticeLevel::Success,
                        text: "Copied last assistant response.".into(),
                    }),
                ];
            }
            let area = body(cx.layout.transcript, cx.focus, state.raw_output);
            let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
            let first = top(state, rows.len(), area.height);
            let page = area.height.saturating_sub(2).max(1) as isize;
            match command.id.as_str() {
                "transcript.scrollUp" | "transcript.scrollDown" => {
                    let delta = if command.id == "transcript.scrollUp" {
                        -5
                    } else {
                        5
                    };
                    scroll(state, rows.len(), area, delta);
                    state.selected = None;
                }
                "transcript.pageUp" => {
                    scroll(state, rows.len(), area, -page);
                    state.selected = None;
                }
                "transcript.pageDown" => {
                    scroll(state, rows.len(), area, page);
                    state.selected = None;
                }
                "transcript.halfPageUp" => {
                    scroll(state, rows.len(), area, -(page / 2).max(1));
                    state.selected = None;
                }
                "transcript.halfPageDown" => {
                    scroll(state, rows.len(), area, (page / 2).max(1));
                    state.selected = None;
                }
                "transcript.lineUp" => {
                    scroll(state, rows.len(), area, -1);
                    state.selected = None;
                }
                "transcript.lineDown" => {
                    scroll(state, rows.len(), area, 1);
                    state.selected = None;
                }
                "transcript.prevPrompt" => {
                    let prompts: Vec<usize> = rows
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| row.user_marker)
                        .map(|(index, _)| index)
                        .collect();
                    if let Some(&target) = prompts.iter().rev().find(|&&idx| idx < first) {
                        state.top = Some(target);
                        state.selected = None;
                    } else if let Some(&target) = prompts.first() {
                        state.top = Some(target);
                        state.selected = None;
                    }
                }
                "transcript.nextPrompt" => {
                    let prompts: Vec<usize> = rows
                        .iter()
                        .enumerate()
                        .filter(|(_, row)| row.user_marker)
                        .map(|(index, _)| index)
                        .collect();
                    if let Some(&target) = prompts.iter().find(|&&idx| idx > first) {
                        let limit = rows.len().saturating_sub(usize::from(area.height));
                        let next = target.min(limit);
                        state.top = (next < limit).then_some(next);
                        state.selected = None;
                    } else {
                        state.top = None;
                        state.selected = None;
                    }
                }
                "transcript.scrollToTop" => {
                    state.cleared_from = 0;
                    state.top = Some(0);
                    state.selected = None;
                }
                "transcript.toggle" => {
                    let target = command
                        .arg
                        .as_deref()
                        .and_then(Fold::parse)
                        .or(state.selected)
                        .or_else(|| {
                            rows.iter()
                                .skip(first)
                                .take(usize::from(area.height))
                                .find_map(|row| row.fold)
                        });
                    if let Some(fold) = target
                        && rows.iter().any(|row| row.fold == Some(fold))
                    {
                        if !state.expanded.remove(&fold) {
                            state.expanded.insert(fold);
                        }
                        if fold != Fold::Thinking || state.top.is_some() {
                            state.top = Some(first);
                        }
                        state.selected = Some(fold);
                    }
                }
                "transcript.nextRow" | "transcript.prevRow" => {
                    let targets = work_rows(&rows);
                    if targets.is_empty() {
                        return Vec::new();
                    }
                    let next = command.id == "transcript.nextRow";
                    let current = targets
                        .iter()
                        .position(|&(_, fold)| Some(fold) == state.selected);
                    let index = match current {
                        Some(i) if next => (i + 1) % targets.len(),
                        Some(i) => (i + targets.len() - 1) % targets.len(),
                        None if next => targets.iter().position(|&(i, _)| i >= first).unwrap_or(0),
                        None => targets
                            .iter()
                            .rposition(|&(i, _)| i < first + usize::from(area.height))
                            .unwrap_or(targets.len() - 1),
                    };
                    let (row, fold) = targets[index];
                    let height = usize::from(area.height);
                    if row < first {
                        state.top = Some(row);
                    } else if row >= first + height {
                        state.top = Some(row.saturating_add(1).saturating_sub(height));
                    }
                    state.selected = Some(fold);
                }
                _ => {}
            }
        }
    }
    Vec::new()
}

const PADDED_MIN_WIDTH: u16 = 40;

fn body(area: Rect, focus: Focus, raw: bool) -> Rect {
    if raw {
        area
    } else if area.width >= PADDED_MIN_WIDTH {
        Rect::new(area.x + 2, area.y, area.width - 5, area.height)
    } else if focus == Focus::Transcript && area.width > 2 {
        Rect::new(area.x + 1, area.y, area.width - 1, area.height)
    } else {
        area
    }
}

fn set_line(buf: &mut Buffer, x: u16, y: u16, line: &ratatui::text::Line<'_>, max_width: u16) {
    let mut x = x;
    let mut remaining_width = max_width;
    for span in line {
        if remaining_width == 0 {
            break;
        }
        let style = line.style.patch(span.style);
        let content = span.content.as_ref();
        let room = buf.area.right().saturating_sub(x).min(remaining_width);
        let count = content.len().min(usize::from(room));
        let boundary = count == content.len() || content.as_bytes()[count].is_ascii();
        if boundary
            && content.as_bytes()[..count]
                .iter()
                .all(|&byte| (b' '..=b'~').contains(&byte))
        {
            for &byte in &content.as_bytes()[..count] {
                let cell = &mut buf[(x, y)];
                if cell.symbol().as_bytes() != [byte] {
                    cell.set_char(char::from(byte));
                }
                cell.set_style(style);
                x += 1;
            }
            remaining_width = remaining_width.saturating_sub(count as u16);
        } else {
            let pos = buf.set_stringn(x, y, content, usize::from(remaining_width), style);
            let used = pos.0.saturating_sub(x);
            x = pos.0;
            remaining_width = remaining_width.saturating_sub(used);
        }
    }
}

fn scrollbar(area: Rect, rows: usize, first: usize, buf: &mut Buffer, theme: &Theme) {
    let height = usize::from(area.height);
    if area.width < PADDED_MIN_WIDTH || rows <= height || height == 0 {
        return;
    }
    let x = area.right() - 2;
    let thumb = (height * height / rows).max(1);
    let offset = (height - thumb) * first.min(rows - height) / (rows - height);
    for (index, y) in (area.y..area.bottom()).enumerate() {
        let (symbol, role) = if (offset..offset + thumb).contains(&index) {
            ("┃", Role::ScrollbarThumb)
        } else {
            ("│", Role::Border)
        };
        buf.set_stringn(x, y, symbol, 1, theme.fg(role));
    }
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let outer = area;
    let inner = body(area, cx.focus, state.raw_output);
    if !state.raw_output && cx.focus == Focus::Transcript && inner != area {
        for y in area.y..area.bottom() {
            buf.set_stringn(area.x, y, "▎", 1, cx.theme.fg(Role::BorderFocus));
        }
    }
    let mut area = inner;
    let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
    let matches = state
        .search
        .as_ref()
        .map(|s| search_matches(&rows, &s.query))
        .unwrap_or_default();
    if let Some(search) = &state.search
        && area.height > 1
    {
        let count = if matches.is_empty() {
            "0 matches".to_owned()
        } else {
            format!(
                "{}/{}",
                search.current.min(matches.len() - 1) + 1,
                matches.len()
            )
        };
        let bar = if search.editing {
            format!(
                " Find: {}_   ({count})   Enter confirm · Ctrl+G next · Esc close",
                search.query
            )
        } else {
            format!(
                " Find: {}   ({count})   n/Enter next · N/Shift+Enter prev · Esc close",
                search.query
            )
        };
        buf.set_style(
            Rect::new(area.x, area.y, area.width, 1),
            cx.theme.pair(Role::Text, Role::HeaderBg),
        );
        buf.set_stringn(
            area.x,
            area.y,
            bar,
            usize::from(area.width),
            cx.theme.pair(Role::Accent, Role::HeaderBg),
        );
        area.y += 1;
        area.height -= 1;
    }
    let first = top(state, rows.len(), area.height);
    if !state.raw_output {
        scrollbar(
            Rect {
                y: area.y,
                height: area.height,
                ..outer
            },
            rows.len(),
            first,
            buf,
            cx.theme,
        );
    }
    let active_match = state
        .search
        .as_ref()
        .and_then(|s| matches.get(s.current).copied());
    for (offset, y) in (area.y..area.bottom()).enumerate() {
        let row_index = first + offset;
        let Some(row) = rows.get(row_index) else {
            break;
        };
        let highlighted = active_match == Some(row_index)
            || (cx.focus == Focus::Transcript && row.fold.is_some() && row.fold == state.selected);
        let selected = state
            .selection
            .and_then(|selection| selection.columns(row, row_index));
        let mut patched;
        let line = if highlighted {
            patched = row.line.as_ref().clone();
            patched.style = patched.style.patch(cx.theme.bg(Role::SelectionBg));
            &patched
        } else {
            row.line.as_ref()
        };
        if line.style.bg.is_some() {
            buf.set_style(Rect::new(area.x, y, area.width, 1), line.style);
        }
        set_line(buf, area.x, y, line, area.width);
        if let Some((from, to)) = selected {
            let from = from.min(area.width);
            let to = to.min(area.width);
            if to > from {
                buf.set_style(
                    Rect::new(area.x + from, y, to - from, 1),
                    cx.theme.bg(Role::SelectionBg),
                );
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::update as dispatch;
    use crate::testing::{booted, press, render};
    use hl_core::{EngineEvent, ReviewFinding, ReviewResult};
    use hl_engine::fake::{after_permission, turn_events};
    use std::path::PathBuf;

    #[test]
    fn optimized_line_drawing_matches_ratatui() {
        let theme = Theme::dark();
        let line = ratatui::text::Line::from(vec![
            ratatui::text::Span::styled("plain ascii", theme.fg(Role::Text)),
            ratatui::text::Span::styled(" é🙂 ", theme.fg(Role::Accent)),
            ratatui::text::Span::raw("tail"),
        ])
        .style(theme.fg(Role::TextMuted));
        let area = Rect::new(0, 0, 14, 1);
        let mut expected = Buffer::empty(area);
        let mut actual = Buffer::empty(area);
        expected.set_line(0, 0, &line, area.width);
        set_line(&mut actual, 0, 0, &line, area.width);
        assert_eq!(actual, expected);
    }

    #[test]
    fn optimized_line_drawing_preserves_truncated_graphemes() {
        let line = ratatui::text::Line::from("e\u{301}");
        let area = Rect::new(0, 0, 1, 1);
        let mut expected = Buffer::empty(area);
        let mut actual = Buffer::empty(area);
        expected.set_line(0, 0, &line, area.width);
        set_line(&mut actual, 0, 0, &line, area.width);
        assert_eq!(actual, expected);
    }

    fn replay(events: impl IntoIterator<Item = AgentEvent>) -> Transcript {
        events.into_iter().collect()
    }

    #[test]
    fn text_deltas_join_into_one_assistant_item() {
        let transcript = replay([
            AgentEvent::TextDelta("Hello ".into()),
            AgentEvent::TextDelta("there".into()),
        ]);
        assert_eq!(
            transcript.items,
            vec![Item::Assistant("Hello there".into())]
        );
    }

    #[test]
    fn a_permission_is_pending_until_it_is_answered() {
        let mut transcript = replay(turn_events("add retry", 1));
        let request = transcript.pending_permission().expect("pending").id.clone();
        transcript.answer_permission(&request, "allow-once");
        assert_eq!(transcript.pending_permission(), None);
    }

    #[test]
    fn switching_permission_mode_at_a_prompt_lets_the_engine_answer_it() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::WaitingPermission,
            }),
        );
        for event in turn_events("add retry", 1) {
            dispatch(&mut state, agent(event));
        }
        let request = state
            .model
            .active_transcript()
            .and_then(Transcript::pending_permission)
            .expect("pending")
            .id
            .clone();
        assert!(render(&state).contains("[y] once [a] always [n] reject"));

        press(&mut state, "alt+a");
        assert!(render(&state).contains("full-access"));
        press(&mut state, "down");
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Engine(hl_core::EngineCommand::SetSessionConfig {
                setting: hl_core::SessionSetting::Permission(mode),
                ..
            }) if mode == "full-access"
        )));

        dispatch(
            &mut state,
            agent(AgentEvent::PermissionResolved {
                id: request,
                option: "allow-once".into(),
            }),
        );
        assert!(!render(&state).contains("[y] once [a] always [n] reject"));
        assert!(
            state
                .model
                .active_transcript()
                .unwrap()
                .pending_permission()
                .is_none()
        );
    }

    #[test]
    fn a_cancelled_turn_leaves_no_pending_permission() {
        let mut transcript = replay(turn_events("add retry", 1));
        transcript.apply(AgentEvent::TurnEnded(StopReason::Cancelled));
        assert_eq!(transcript.pending_permission(), None);
    }

    #[test]
    fn a_tool_update_changes_the_existing_work_row() {
        let mut events = turn_events("add retry", 1);
        events.extend(after_permission(true, 1));
        let transcript = replay(events);
        let tools: Vec<&ToolCall> = transcript
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Tool(call) => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 4);
        assert!(
            tools
                .iter()
                .all(|call| call.status == hl_core::ToolStatus::Completed)
        );
        let plans = transcript
            .items
            .iter()
            .filter(|item| matches!(item, Item::Plan(_)))
            .count();
        assert_eq!(plans, 1);
    }

    #[test]
    fn fake_tui_plan_shows_latex_and_a_flowchart() {
        let mut state = booted(120, 40);
        let session = state
            .model
            .sessions()
            .find(|s| s.title == "tui-plan")
            .unwrap()
            .id;
        dispatch(&mut state, Action::SelectSession(session));
        let screen = render(&state);
        assert!(screen.contains("Inline math: αᵢ², e⁻ˣ and x ∈ ℝ."));
        assert!(screen.contains("E = mc²"));
        assert!(screen.contains("σ = "));
        assert!(screen.contains("╲╱"));
        assert!(screen.contains("∑ᵢ₌₁ᴺ (xᵢ - μ)²"));
        assert!(screen.contains("Prices like $5/$10 stay as typed."));
        assert!(screen.contains("│ Input │──▶│ Model │──▶│ Output │"));
        assert!(screen.contains("└─▶ Good?"));
        assert!(screen.contains("├─yes─▶ Ship"));
        assert!(screen.contains("└─no─▶ Model"));
    }

    #[test]
    fn dragging_over_the_transcript_selects_and_copies_text() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(
                    "Plain line one\n\n$$\\frac{a}{b}$$\n\nTail words".into(),
                ),
            }),
        );
        let find = |state: &crate::app::AppState, needle: &str| {
            let screen = render(state);
            screen
                .lines()
                .enumerate()
                .find_map(|(row, line)| {
                    line.find(needle).map(|at| {
                        (
                            unicode_width::UnicodeWidthStr::width(&line[..at]) as u16,
                            row as u16,
                        )
                    })
                })
                .unwrap()
        };
        let mouse = |kind, (column, row): (u16, u16)| {
            Action::Mouse(MouseEvent {
                kind,
                column,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        let copied = |effects: &[Effect]| {
            effects.iter().find_map(|effect| match effect {
                Effect::CopyText(text) => Some(text.clone()),
                _ => None,
            })
        };
        let left = MouseButton::Left;
        let (x, y) = find(&state, "Plain line one");
        dispatch(&mut state, mouse(MouseEventKind::Down(left), (x, y)));
        dispatch(&mut state, mouse(MouseEventKind::Drag(left), (x + 4, y)));
        let effects = dispatch(&mut state, mouse(MouseEventKind::Up(left), (x + 4, y)));
        assert_eq!(copied(&effects).as_deref(), Some("Plain"));

        let (x, y) = find(&state, "line one");
        let (_, bar) = find(&state, "─");
        dispatch(&mut state, mouse(MouseEventKind::Down(left), (x, y)));
        dispatch(&mut state, mouse(MouseEventKind::Drag(left), (x + 1, bar)));
        let effects = dispatch(&mut state, mouse(MouseEventKind::Up(left), (x + 1, bar)));
        assert_eq!(
            copied(&effects).as_deref(),
            Some("line one\n$$\\frac{a}{b}$$")
        );

        let (x, y) = find(&state, "Tail words");
        dispatch(&mut state, mouse(MouseEventKind::Down(left), (x, y)));
        let effects = dispatch(&mut state, mouse(MouseEventKind::Up(left), (x, y)));
        assert_eq!(copied(&effects), None);
    }

    #[test]
    fn streamed_latex_renders_in_the_transcript() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let append = |text: &str| {
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(text.into()),
            })
        };
        dispatch(&mut state, append(r"Read $\alpha_i^2"));
        dispatch(&mut state, append("$ here.\n\n$$E=mc^{2}$$\n\n"));
        dispatch(
            &mut state,
            append(r"Source `$x^2$`, $\frac{a}{b}$ and $\unknown{x}$ cost $5/$10."),
        );
        let screen = render(&state);
        assert!(screen.contains("Read αᵢ² here."));
        assert!(screen.contains("E=mc²"));
        assert!(screen.contains(r"Source $x^2$, a/b and $\unknown{x}$ cost $5/$10."));
    }

    #[test]
    fn the_transcript_expands_work_and_renders_markdown() {
        let mut state = booted(160, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        dispatch(
            &mut state,
            agent(AgentEvent::TextDelta(
                "# A heading\n\nUse **bold**, and `inline`.\n\n```rust\nfn work() {}\n```".into(),
            )),
        );
        for i in 0..2 {
            dispatch(
                &mut state,
                agent(AgentEvent::Diff(hl_core::FileDiff {
                    path: PathBuf::from(format!("file{i}.rs")),
                    old_text: Some("old line\n".into()),
                    new_text: "new line\n".into(),
                })),
            );
        }
        let screen = render(&state);
        assert!(screen.contains("A heading") && screen.contains("Use bold, and inline."));
        assert!(screen.contains("fn work() {}") && !screen.contains("```"));
        assert!(screen.contains("2 work rows") && !screen.contains("old line"));
        dispatch(
            &mut state,
            Action::Command(Command::new("focus.transcript")),
        );
        press(&mut state, "tab");
        press(&mut state, "enter");
        assert!(render(&state).contains("file1.rs"));
        press(&mut state, "tab");
        press(&mut state, "enter");
        assert!(render(&state).contains("+new line"));
    }

    #[test]
    fn a_running_turn_shows_a_thinking_bar_that_expands_to_its_commands() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let at = |ms| chrono::DateTime::from_timestamp_millis(ms).unwrap();
        dispatch(&mut state, Action::Tick(at(0)));
        assert!(!render(&state).contains("thinking."));
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Running,
            }),
        );
        let screen = render(&state);
        assert!(screen.contains("▸ thinking.") && !screen.contains("thinking.."));
        dispatch(&mut state, Action::Tick(at(THINKING_FRAME_MS)));
        assert!(render(&state).contains("thinking.."));
        dispatch(&mut state, Action::Tick(at(2 * THINKING_FRAME_MS)));
        assert!(render(&state).contains("thinking..."));

        dispatch(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::ToolCall(ToolCall {
                    id: ToolCallId::new("probe"),
                    kind: hl_core::ToolKind::Execute,
                    title: "cargo test -p probe".into(),
                    status: hl_core::ToolStatus::InProgress,
                    content: Vec::new(),
                }),
            }),
        );
        let screen = render(&state);
        assert!(screen.contains("thinking...  · 1 command"));
        let (row, _) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("▸ thinking"))
            .unwrap();
        let column = screen.lines().nth(row).unwrap().find('▸').unwrap();
        let column = screen.lines().nth(row).unwrap()[..column].chars().count();
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            dispatch(
                &mut state,
                Action::Mouse(MouseEvent {
                    kind,
                    column: column as u16,
                    row: row as u16,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        }
        let screen = render(&state);
        assert!(screen.contains("▾ thinking"));
        assert!(screen.contains("      ● $ cargo test -p probe"));

        dispatch(
            &mut state,
            Action::Engine(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Idle,
            }),
        );
        assert!(!render(&state).contains("thinking..."));
    }

    #[test]
    fn scrolling_the_transcript_holds_the_view_until_end() {
        let mut state = booted(60, 10);
        press(&mut state, "alt+1");
        dispatch(
            &mut state,
            Action::Command(Command::new("focus.transcript")),
        );
        let session = state.model.active.unwrap();
        let append = |text| {
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(text),
            })
        };
        let paragraphs: String = (0..20).map(|n| format!("Line {n:02}\n\n")).collect();
        dispatch(&mut state, append(paragraphs));
        press(&mut state, "home");
        assert!(render(&state).contains("◆ Hyperlattice"));
        dispatch(&mut state, append("Latest streamed line".into()));
        assert!(render(&state).contains("◆ Hyperlattice"));
        assert!(!render(&state).contains("Latest streamed line"));
        press(&mut state, "end");
        assert!(render(&state).contains("Latest streamed line"));
    }

    #[test]
    fn verbose_thinking_search_and_copy_last_work() {
        let mut state = booted(120, 40);
        press(&mut state, "alt+4");
        assert!(render(&state).contains("thinking  The token refresh"));
        assert_eq!(press(&mut state, "alt+t"), vec![Effect::SavePrefs]);
        assert!(!render(&state).contains("thinking  The token refresh"));
        assert_eq!(press(&mut state, "alt+o"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("MAX_ATTEMPTS"));

        press(&mut state, "ctrl+f");
        crate::testing::type_text(&mut state, "backoff");
        assert!(render(&state).contains("Find: backoff"));
        press(&mut state, "enter");
        press(&mut state, "esc");
        press(&mut state, "esc");

        let effects = press(&mut state, "ctrl+x");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CopyText(t) if t.contains("retries with backoff")))
        );

        crate::testing::type_text(&mut state, "/copy");
        press(&mut state, "enter");
        assert!(render(&state).contains("Copy from transcript"));
        assert!(render(&state).contains("Code block 1 (rust)"));
        let effects = press(&mut state, "enter");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CopyText(t) if t.contains("retries with backoff")))
        );
    }

    #[test]
    fn verification_failures_round_trip_and_are_repairable() {
        let mut transcript = Transcript::default();
        transcript.apply(AgentEvent::ShellOutput {
            command: "cargo test --workspace".into(),
            output: "test failed".into(),
            exit_code: Some(1),
            local_only: false,
            verification: true,
        });
        assert_eq!(
            transcript.latest_verification_failure(),
            Some(("cargo test --workspace", "test failed"))
        );
        transcript.apply(AgentEvent::ShellOutput {
            command: "cargo test --workspace".into(),
            output: "timed out".into(),
            exit_code: None,
            local_only: false,
            verification: true,
        });
        assert_eq!(
            transcript.latest_verification_failure(),
            Some(("cargo test --workspace", "timed out"))
        );
        transcript.apply(AgentEvent::ShellOutput {
            command: "cargo test --workspace".into(),
            output: "passed".into(),
            exit_code: Some(0),
            local_only: false,
            verification: true,
        });
        assert_eq!(transcript.latest_verification_failure(), None);
        let jsonl = transcript.to_jsonl_with_cwd("Demo", None);
        let (_, _, events) = Transcript::from_jsonl(&jsonl);
        assert!(events.iter().any(|event| matches!(
            event,
            AgentEvent::ShellOutput {
                verification: true,
                exit_code: Some(1),
                ..
            }
        )));
    }

    #[test]
    fn raw_mode_clear_view_prompt_jumps_and_jsonl_html_export_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+4");
        press(&mut state, "ctrl+home");
        assert!(render(&state).contains("◆ Hyperlattice"));
        assert_eq!(press(&mut state, "alt+r"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("◆ Hyperlattice"));
        assert_eq!(press(&mut state, "alt+r"), vec![Effect::SavePrefs]);

        press(&mut state, "ctrl+down");
        assert!(render(&state).contains("split the db module"));
        press(&mut state, "ctrl+end");

        press(&mut state, "ctrl+l");
        assert!(!render(&state).contains("split the db module"));
        press(&mut state, "ctrl+l");
        assert!(render(&state).contains("split the db module"));

        let mut transcript = Transcript::default();
        transcript.apply(AgentEvent::ReviewResult(ReviewResult {
            findings: vec![ReviewFinding {
                title: "Preserve queued input".into(),
                body: "Cancellation drops the draft.".into(),
                priority: 1,
                confidence_pct: Some(87),
                path: "/tmp/src/app.rs".into(),
                line_start: 10,
                line_end: 12,
            }],
            overall_correctness: "patch is incorrect".into(),
            overall_explanation: "One issue remains.".into(),
            overall_confidence_pct: Some(90),
        }));
        let markdown = transcript.to_markdown("Demo");
        assert!(markdown.contains("## Review") && markdown.contains("Preserve queued input"));
        let html = transcript.to_html("Demo");
        assert!(html.contains("<!doctype html>") && html.contains("Demo"));
        let jsonl =
            transcript.to_jsonl_with_cwd("Demo", Some(std::path::Path::new("/tmp/reviewed")));
        let (title, cwd, events) = Transcript::from_jsonl(&jsonl);
        assert_eq!(title.as_deref(), Some("Demo"));
        assert_eq!(cwd.as_deref(), Some(std::path::Path::new("/tmp/reviewed")));
        assert!(!events.is_empty());
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::ReviewResult(result) if result.findings[0].title == "Preserve queued input"))
        );
    }

    #[test]
    fn owned_events_consume_large_payloads_without_cloning() {
        let mut transcript = Transcript::default();

        let user_text = "u".repeat(16 * 1024);
        let user_ptr = user_text.as_ptr();
        transcript.apply(AgentEvent::UserMessage(user_text));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::User(stored)) if stored.as_ptr() == user_ptr
        ));

        transcript.apply(AgentEvent::TextDelta(String::new()));
        let assistant_text = "a".repeat(32 * 1024);
        let assistant_ptr = assistant_text.as_ptr();
        transcript.apply(AgentEvent::TextDelta(assistant_text));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Assistant(stored)) if stored.as_ptr() == assistant_ptr
        ));
        transcript.apply(AgentEvent::TextDelta(" tail".into()));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Assistant(stored)) if stored.ends_with(" tail")
        ));

        transcript.apply(AgentEvent::ThoughtDelta(String::new()));
        let thought_text = "t".repeat(16 * 1024);
        let thought_ptr = thought_text.as_ptr();
        transcript.apply(AgentEvent::ThoughtDelta(thought_text));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Thought(stored)) if stored.as_ptr() == thought_ptr
        ));

        let call_id = ToolCallId::new("tool-1");
        let call_title = "Read large file".to_owned();
        let call_title_ptr = call_title.as_ptr();
        let call_body = "b".repeat(24 * 1024);
        let call_body_ptr = call_body.as_ptr();
        let call_content = vec![ToolContent::Text(call_body)];
        let call_content_ptr = call_content.as_ptr();
        transcript.apply(AgentEvent::ToolCall(ToolCall {
            id: call_id.clone(),
            kind: hl_core::ToolKind::Read,
            title: call_title,
            status: ToolStatus::InProgress,
            content: call_content,
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Tool(call))
                if call.title.as_ptr() == call_title_ptr
                    && call.content.as_ptr() == call_content_ptr
                    && matches!(
                        call.content.first(),
                        Some(ToolContent::Text(text)) if text.as_ptr() == call_body_ptr
                    )
        ));

        let updated_title = "Read large file (done)".to_owned();
        let updated_title_ptr = updated_title.as_ptr();
        let updated_body = "c".repeat(24 * 1024);
        let updated_body_ptr = updated_body.as_ptr();
        let updated_content = vec![ToolContent::Text(updated_body)];
        let updated_content_ptr = updated_content.as_ptr();
        transcript.apply(AgentEvent::ToolUpdate(hl_core::ToolUpdate {
            id: call_id,
            status: Some(ToolStatus::Completed),
            title: Some(updated_title),
            content: Some(updated_content),
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Tool(call))
                if call.status == ToolStatus::Completed
                    && call.title.as_ptr() == updated_title_ptr
                    && call.content.as_ptr() == updated_content_ptr
                    && matches!(
                        call.content.first(),
                        Some(ToolContent::Text(text)) if text.as_ptr() == updated_body_ptr
                    )
        ));

        let old_text = "o".repeat(16 * 1024);
        let old_ptr = old_text.as_ptr();
        let new_text = "n".repeat(16 * 1024);
        let new_ptr = new_text.as_ptr();
        transcript.apply(AgentEvent::Diff(FileDiff {
            path: PathBuf::from("src/lib.rs"),
            old_text: Some(old_text),
            new_text,
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Diff(diff))
                if diff.old_text.as_deref().map(str::as_ptr) == Some(old_ptr)
                    && diff.new_text.as_ptr() == new_ptr
        ));

        let plan = vec![PlanItem {
            content: "Step 1".into(),
            status: hl_core::PlanStatus::InProgress,
        }];
        let plan_ptr = plan.as_ptr();
        transcript.apply(AgentEvent::Plan(plan));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Plan(items)) if items.as_ptr() == plan_ptr
        ));

        let updated_plan = vec![PlanItem {
            content: "Step 1".into(),
            status: hl_core::PlanStatus::Completed,
        }];
        let updated_plan_ptr = updated_plan.as_ptr();
        transcript.apply(AgentEvent::Plan(updated_plan));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Plan(items)) if items.as_ptr() == updated_plan_ptr
        ));

        let proposal_summary = "p".repeat(8 * 1024);
        let proposal_summary_ptr = proposal_summary.as_ptr();
        transcript.apply(AgentEvent::PlanProposal(PlanProposal {
            id: RequestId::new("plan-1"),
            title: "Plan".into(),
            summary: proposal_summary,
            steps: Vec::new(),
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::PlanProposal(item)) if item.proposal.summary.as_ptr() == proposal_summary_ptr
        ));

        let perm_title = "Run cargo test".to_owned();
        let perm_title_ptr = perm_title.as_ptr();
        let perm_options = vec![PermissionOption {
            id: "allow-once".into(),
            label: "Allow once".into(),
            kind: hl_core::PermissionKind::AllowOnce,
        }];
        let perm_options_ptr = perm_options.as_ptr();
        transcript.apply(AgentEvent::PermissionRequest {
            id: RequestId::new("perm-1"),
            tool_call: None,
            title: perm_title,
            options: perm_options,
        });
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Permission(prompt))
                if prompt.title.as_ptr() == perm_title_ptr
                    && prompt.options.as_ptr() == perm_options_ptr
        ));

        let question_title = "Pick a strategy".to_owned();
        let question_title_ptr = question_title.as_ptr();
        let questions = vec![AgentQuestion {
            header: "Strategy".into(),
            question: "Which option?".into(),
            options: Vec::new(),
            multi_select: false,
        }];
        let questions_ptr = questions.as_ptr();
        transcript.apply(AgentEvent::QuestionRequest {
            id: RequestId::new("q-1"),
            title: question_title,
            questions,
        });
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Question(prompt))
                if prompt.title.as_ptr() == question_title_ptr
                    && prompt.questions.as_ptr() == questions_ptr
        ));

        let subagent_summary = "s".repeat(8 * 1024);
        let subagent_summary_ptr = subagent_summary.as_ptr();
        transcript.apply(AgentEvent::SubagentUpdate(SubagentInfo {
            id: "sub-1".into(),
            title: "Worker".into(),
            kind: "explore".into(),
            status: ToolStatus::InProgress,
            summary: subagent_summary,
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Subagent(info)) if info.summary.as_ptr() == subagent_summary_ptr
        ));

        let review_explanation = "r".repeat(8 * 1024);
        let review_explanation_ptr = review_explanation.as_ptr();
        let findings = vec![ReviewFinding {
            title: "Finding".into(),
            body: "Details".into(),
            priority: 1,
            confidence_pct: Some(90),
            path: PathBuf::from("src/lib.rs"),
            line_start: 1,
            line_end: 2,
        }];
        let findings_ptr = findings.as_ptr();
        transcript.apply(AgentEvent::ReviewResult(ReviewResult {
            findings,
            overall_correctness: "ok".into(),
            overall_explanation: review_explanation,
            overall_confidence_pct: Some(90),
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Review(result))
                if result.overall_explanation.as_ptr() == review_explanation_ptr
                    && result.findings.as_ptr() == findings_ptr
        ));

        let summary = "k".repeat(8 * 1024);
        let summary_ptr = summary.as_ptr();
        transcript.apply(AgentEvent::Compacted {
            summary,
            before_tokens: Some(100),
            after_tokens: Some(20),
        });
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Compacted { summary, .. }) if summary.as_ptr() == summary_ptr
        ));

        let shell_cmd = "cargo test".to_owned();
        let shell_cmd_ptr = shell_cmd.as_ptr();
        let shell_out = "x".repeat(32 * 1024);
        let shell_out_ptr = shell_out.as_ptr();
        transcript.apply(AgentEvent::ShellOutput {
            command: shell_cmd,
            output: shell_out,
            exit_code: Some(0),
            local_only: false,
            verification: true,
        });
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Shell {
                command, output, ..
            }) if command.as_ptr() == shell_cmd_ptr && output.as_ptr() == shell_out_ptr
        ));

        let note = "n".repeat(4 * 1024);
        let note_ptr = note.as_ptr();
        transcript.apply(AgentEvent::StatusNote(note));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::StatusNote(stored)) if stored.as_ptr() == note_ptr
        ));

        let err_msg = "e".repeat(4 * 1024);
        let err_msg_ptr = err_msg.as_ptr();
        transcript.apply(AgentEvent::Error(ProviderError {
            message: err_msg,
            retryable: true,
        }));
        assert!(matches!(
            transcript.items.last(),
            Some(Item::Error(error)) if error.message.as_ptr() == err_msg_ptr
        ));
    }

    #[test]
    fn tool_and_subagent_indices_stay_consistent_across_updates_and_truncation() {
        let mut transcript = Transcript::default();
        transcript.apply(AgentEvent::UserMessage("turn 0".into()));
        transcript.apply(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new("t0"),
            kind: hl_core::ToolKind::Read,
            title: "read 0".into(),
            status: ToolStatus::InProgress,
            content: Vec::new(),
        }));
        transcript.apply(AgentEvent::SubagentUpdate(SubagentInfo {
            id: "s0".into(),
            title: "sub 0".into(),
            kind: "explore".into(),
            status: ToolStatus::InProgress,
            summary: "running".into(),
        }));
        transcript.apply(AgentEvent::Plan(vec![PlanItem {
            content: "turn 0 plan".into(),
            status: hl_core::PlanStatus::Completed,
        }]));

        transcript.apply(AgentEvent::UserMessage("turn 1".into()));
        for index in 1..=200 {
            transcript.apply(AgentEvent::ToolCall(ToolCall {
                id: ToolCallId::new(format!("t{index}")),
                kind: hl_core::ToolKind::Execute,
                title: format!("cmd {index}"),
                status: ToolStatus::InProgress,
                content: Vec::new(),
            }));
        }
        transcript.apply(AgentEvent::SubagentUpdate(SubagentInfo {
            id: "s1".into(),
            title: "sub 1".into(),
            kind: "explore".into(),
            status: ToolStatus::InProgress,
            summary: "working".into(),
        }));
        transcript.apply(AgentEvent::ToolUpdate(hl_core::ToolUpdate {
            id: ToolCallId::new("t200"),
            status: Some(ToolStatus::Completed),
            title: Some("cmd 200 done".into()),
            content: Some(vec![ToolContent::Text("ok".into())]),
        }));
        transcript.apply(AgentEvent::SubagentUpdate(SubagentInfo {
            id: "s1".into(),
            title: "sub 1".into(),
            kind: "explore".into(),
            status: ToolStatus::Completed,
            summary: "done".into(),
        }));

        transcript.truncate_to_turn(1);
        assert_eq!(transcript.items.len(), 4);

        transcript.apply(AgentEvent::ToolUpdate(hl_core::ToolUpdate {
            id: ToolCallId::new("t200"),
            status: Some(ToolStatus::Failed),
            title: Some("stale".into()),
            content: None,
        }));
        assert_eq!(transcript.items.len(), 4);

        transcript.apply(AgentEvent::ToolUpdate(hl_core::ToolUpdate {
            id: ToolCallId::new("t0"),
            status: Some(ToolStatus::Completed),
            title: Some("read 0 done".into()),
            content: None,
        }));
        transcript.apply(AgentEvent::SubagentUpdate(SubagentInfo {
            id: "s0".into(),
            title: "sub 0".into(),
            kind: "explore".into(),
            status: ToolStatus::Completed,
            summary: "finished".into(),
        }));
        assert!(matches!(
            &transcript.items[1],
            Item::Tool(call) if call.status == ToolStatus::Completed && call.title == "read 0 done"
        ));
        assert!(matches!(
            &transcript.items[2],
            Item::Subagent(info) if info.status == ToolStatus::Completed && info.summary == "finished"
        ));

        transcript.apply(AgentEvent::ToolCall(ToolCall {
            id: ToolCallId::new("t200"),
            kind: hl_core::ToolKind::Execute,
            title: "recreated".into(),
            status: ToolStatus::Pending,
            content: Vec::new(),
        }));
        transcript.apply(AgentEvent::SubagentUpdate(SubagentInfo {
            id: "s1".into(),
            title: "sub 1 recreated".into(),
            kind: "explore".into(),
            status: ToolStatus::Pending,
            summary: "fresh".into(),
        }));
        assert_eq!(transcript.items.len(), 6);
        assert!(matches!(
            &transcript.items[4],
            Item::Tool(call) if call.id == ToolCallId::new("t200") && call.title == "recreated"
        ));
        assert!(matches!(
            &transcript.items[5],
            Item::Subagent(info) if info.id == "s1" && info.summary == "fresh"
        ));
    }
}

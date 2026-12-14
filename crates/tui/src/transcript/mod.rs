mod math;
mod mermaid;
mod render;

use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::keymap::Keymap;
use crate::model::{HISTORY_SYNC_CHUNK, Model};
use crate::picker::{self, Purpose};
use crate::prefs::{Prefs, WorkVisibility};
use crate::theme::{Role, Theme};
use crate::{paths, ui};
use hashbrown::HashMap;
use hl_core::{
    AgentEvent, AgentQuestion, EngineCommand, FileDiff, Notice, NoticeLevel, PermissionOption,
    PlanDecision, PlanItem, PlanProposal, ProviderError, QuestionAnswers, RequestId, ReviewResult,
    SessionStatus, StopReason, SubagentInfo, ToolCall, ToolCallId, ToolContent, ToolStatus,
    ToolUpdate, fold_search_text,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::text::Line;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, Debug, Default)]
struct PromptState {
    open_counts: [u32; 3],
}

impl PromptState {
    const PERMISSION: usize = 0;
    const QUESTION: usize = 1;
    const PLAN: usize = 2;

    fn add(&mut self, kind: usize) {
        self.open_counts[kind] = self.open_counts[kind].saturating_add(1);
    }

    fn open(&self, kind: usize) -> bool {
        self.open_counts[kind] != 0
    }

    fn any_open(&self) -> bool {
        self.open_counts.iter().any(|count| *count != 0)
    }

    fn close(&mut self, kind: usize) {
        self.open_counts[kind] = self.open_counts[kind].saturating_sub(1);
    }

    fn clear(&mut self) {
        self.open_counts = [0; 3];
    }
}

#[derive(Clone, Debug)]
pub struct Transcript {
    pub items: Vec<Item>,
    request_positions: HashMap<RequestId, usize>,
    orphan_tool_updates: HashMap<ToolCallId, ToolUpdate>,
    prompt_state: PromptState,
    verification_status: Option<bool>,
    generation: u64,
    revision: u64,
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

impl Default for Transcript {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            request_positions: HashMap::new(),
            orphan_tool_updates: HashMap::new(),
            prompt_state: PromptState::default(),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingPrompt {
    Permission,
    Input,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionPrompt {
    pub id: RequestId,
    pub tool_call: Option<ToolCallId>,
    pub title: String,
    pub detail: Option<String>,
    pub options: Vec<PermissionOption>,
    pub answer: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionPrompt {
    pub id: RequestId,
    pub title: String,
    pub questions: Vec<AgentQuestion>,
    pub answers: Option<QuestionAnswers>,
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

fn push_html_escaped(out: &mut String, text: &str) {
    let mut copied = 0;
    for (index, character) in text.char_indices() {
        let escaped = match character {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            _ => continue,
        };
        out.push_str(&text[copied..index]);
        out.push_str(escaped);
        copied = index + character.len_utf8();
    }
    out.push_str(&text[copied..]);
}

impl Transcript {
    pub(crate) fn cache_key(&self) -> (u64, u64) {
        (self.generation, self.revision)
    }

    fn track_prompt_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::PermissionRequest { .. } => {
                self.prompt_state.add(PromptState::PERMISSION);
            }
            AgentEvent::QuestionRequest { .. } => {
                self.prompt_state.add(PromptState::QUESTION);
            }
            AgentEvent::PlanProposal(_) => {
                self.prompt_state.add(PromptState::PLAN);
            }
            AgentEvent::UserMessage(_) | AgentEvent::TurnEnded(_) | AgentEvent::Error(_) => {
                self.prompt_state.clear();
            }
            _ => {}
        }
    }

    fn track_prompt_item(state: &mut PromptState, item: &Item) {
        match item {
            Item::Permission(prompt) if prompt.answer.is_none() => {
                state.add(PromptState::PERMISSION);
            }
            Item::Question(prompt) if prompt.answers.is_none() => {
                state.add(PromptState::QUESTION);
            }
            Item::PlanProposal(proposal) if proposal.decision.is_none() => {
                state.add(PromptState::PLAN);
            }
            Item::User(_) | Item::TurnEnd(_) | Item::Error(_) => {
                state.clear();
            }
            _ => {}
        }
    }

    fn rebuild_prompt_state(&mut self) {
        self.prompt_state.clear();
        for item in &self.items {
            Self::track_prompt_item(&mut self.prompt_state, item);
        }
    }

    pub fn apply(&mut self, event: &AgentEvent) {
        self.track_prompt_event(event);
        if !matches!(
            event,
            AgentEvent::PermissionResolved { .. } | AgentEvent::QuestionResolved { .. }
        ) {
            self.revision += 1;
        }
        match event {
            AgentEvent::UserMessage(text) => self.push_user(text),
            AgentEvent::TextItemStarted => {}
            AgentEvent::TextDelta(text) => match self.items.last_mut() {
                Some(Item::Assistant(existing)) => existing.push_str(text),
                _ => self.items.push(Item::Assistant(text.clone())),
            },
            AgentEvent::ThoughtDelta(text) => match self.items.last_mut() {
                Some(Item::Thought(existing)) => existing.push_str(text),
                _ => self.items.push(Item::Thought(text.clone())),
            },
            AgentEvent::ToolCall(call) => {
                let mut call = call.clone();
                self.merge_orphan_tool_update(&mut call);
                match self.tool_mut(&call.id) {
                    Some(existing) => *existing = call,
                    None => self.items.push(Item::Tool(call)),
                }
            }
            AgentEvent::ToolUpdate(update) => {
                let applied = if let Some(call) = self.tool_mut(&update.id) {
                    Self::apply_tool_update(call, update);
                    true
                } else {
                    false
                };
                if !applied {
                    self.remember_tool_update(update.clone());
                }
            }
            AgentEvent::Diff(diff) => self.items.push(Item::Diff(diff.clone())),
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
                    Some(existing) => *existing = Item::Plan(plan.clone()),
                    None => self.items.push(Item::Plan(plan.clone())),
                }
            }
            AgentEvent::PlanProposal(proposal) => {
                self.items.push(Item::PlanProposal(PlanProposalItem {
                    proposal: proposal.clone(),
                    decision: None,
                }))
            }
            AgentEvent::PermissionRequest {
                id,
                tool_call,
                title,
                detail,
                options,
            } => self.push_prompt_item(Item::Permission(PermissionPrompt {
                id: id.clone(),
                tool_call: tool_call.clone(),
                title: title.clone(),
                detail: detail.clone(),
                options: options.clone(),
                answer: None,
            })),
            AgentEvent::PermissionResolved { id, option } => self.answer_permission(id, option),
            AgentEvent::QuestionRequest {
                id,
                title,
                questions,
            } => self.push_prompt_item(Item::Question(QuestionPrompt {
                id: id.clone(),
                title: title.clone(),
                questions: questions.clone(),
                answers: None,
            })),
            AgentEvent::QuestionResolved { id, answers } => {
                self.answer_question(id, answers.clone())
            }
            AgentEvent::SubagentUpdate(info) => match self.subagent_mut(&info.id) {
                Some(existing) => *existing = info.clone(),
                None => self.items.push(Item::Subagent(info.clone())),
            },
            AgentEvent::ReviewResult(result) => self.items.push(Item::Review(result.clone())),
            AgentEvent::Compacted {
                summary,
                before_tokens,
                after_tokens,
            } => self.items.push(Item::Compacted {
                summary: summary.clone(),
                before_tokens: *before_tokens,
                after_tokens: *after_tokens,
            }),
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                local_only,
                verification,
            } => {
                if *verification {
                    self.verification_status = Some(matches!(exit_code, Some(0)));
                }
                self.items.push(Item::Shell {
                    command: command.clone(),
                    output: output.clone(),
                    exit_code: *exit_code,
                    local_only: *local_only,
                    verification: *verification,
                });
            }
            AgentEvent::StatusNote(note) => self.items.push(Item::StatusNote(note.clone())),
            AgentEvent::TurnEnded(reason) => {
                if !matches!(self.items.last(), Some(Item::TurnEnd(existing)) if existing == reason)
                {
                    self.items.push(Item::TurnEnd(*reason));
                }
            }
            AgentEvent::Error(error) => self.items.push(Item::Error(error.clone())),
        }
    }

    pub fn apply_owned(&mut self, event: AgentEvent) {
        self.track_prompt_event(&event);
        match event {
            AgentEvent::ToolCall(mut call) => {
                self.revision += 1;
                self.merge_orphan_tool_update(&mut call);
                match self.tool_mut(&call.id) {
                    Some(existing) => *existing = call,
                    None => self.items.push(Item::Tool(call)),
                }
            }
            AgentEvent::ToolUpdate(update) => {
                self.revision += 1;
                let applied = if let Some(call) = self.tool_mut(&update.id) {
                    Self::apply_tool_update(call, &update);
                    true
                } else {
                    false
                };
                if !applied {
                    self.remember_tool_update(update);
                }
            }
            AgentEvent::Diff(diff) => {
                self.revision += 1;
                self.items.push(Item::Diff(diff));
            }
            AgentEvent::Plan(plan) => {
                self.revision += 1;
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
                self.revision += 1;
                self.items.push(Item::PlanProposal(PlanProposalItem {
                    proposal,
                    decision: None,
                }));
            }
            AgentEvent::PermissionRequest {
                id,
                tool_call,
                title,
                detail,
                options,
            } => {
                self.revision += 1;
                self.push_prompt_item(Item::Permission(PermissionPrompt {
                    id,
                    tool_call,
                    title,
                    detail,
                    options,
                    answer: None,
                }));
            }
            AgentEvent::PermissionResolved { id, option } => {
                self.answer_permission_owned(&id, option)
            }
            AgentEvent::QuestionRequest {
                id,
                title,
                questions,
            } => {
                self.revision += 1;
                self.push_prompt_item(Item::Question(QuestionPrompt {
                    id,
                    title,
                    questions,
                    answers: None,
                }));
            }
            AgentEvent::QuestionResolved { id, answers } => self.answer_question(&id, answers),
            AgentEvent::SubagentUpdate(info) => {
                self.revision += 1;
                match self.subagent_mut(&info.id) {
                    Some(existing) => *existing = info,
                    None => self.items.push(Item::Subagent(info)),
                }
            }
            AgentEvent::ReviewResult(result) => {
                self.revision += 1;
                self.items.push(Item::Review(result));
            }
            AgentEvent::Compacted {
                summary,
                before_tokens,
                after_tokens,
            } => {
                self.revision += 1;
                self.items.push(Item::Compacted {
                    summary,
                    before_tokens,
                    after_tokens,
                });
            }
            AgentEvent::ShellOutput {
                command,
                output,
                exit_code,
                local_only,
                verification,
            } => {
                self.revision += 1;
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
            AgentEvent::StatusNote(note) => {
                self.revision += 1;
                self.items.push(Item::StatusNote(note));
            }
            AgentEvent::Error(error) => {
                self.revision += 1;
                self.items.push(Item::Error(error));
            }
            other => self.apply(&other),
        }
    }

    fn prompt_request_id(item: &Item) -> Option<&RequestId> {
        match item {
            Item::Permission(prompt) => Some(&prompt.id),
            Item::Question(prompt) => Some(&prompt.id),
            _ => None,
        }
    }

    fn index_prompt(&mut self, index: usize, item: &Item) {
        if let Some(id) = Self::prompt_request_id(item) {
            self.request_positions.insert(id.clone(), index);
        }
    }

    fn push_prompt_item(&mut self, item: Item) {
        let index = self.items.len();
        self.index_prompt(index, &item);
        self.items.push(item);
    }

    pub(crate) fn extend_items(&mut self, items: impl IntoIterator<Item = Item>) {
        let mut items: Vec<_> = items.into_iter().collect();
        self.merge_orphan_tool_updates(&mut items);
        let before = self.items.len();
        self.items.extend(items);
        if self.items.len() != before {
            for index in before..self.items.len() {
                Self::track_prompt_item(&mut self.prompt_state, &self.items[index]);
                if let Some(id) = Self::prompt_request_id(&self.items[index]).cloned() {
                    self.request_positions.insert(id, index);
                }
            }
            self.revision += 1;
        }
    }

    pub(crate) fn prepend_items(&mut self, items: impl IntoIterator<Item = Item>) {
        let mut items: Vec<_> = items.into_iter().collect();
        self.merge_orphan_tool_updates(&mut items);
        let before = self.items.len();
        self.items.splice(0..0, items);
        let added = self.items.len() - before;
        if added == 0 {
            return;
        }
        for position in self.request_positions.values_mut() {
            *position += added;
        }
        for index in 0..added {
            if let Some(id) = Self::prompt_request_id(&self.items[index]).cloned() {
                self.request_positions.insert(id, index);
            }
        }
        self.rebuild_prompt_state();
        self.generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.revision = 0;
    }

    pub fn push_user(&mut self, text: &str) {
        self.prompt_state.clear();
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
        self.request_positions.retain(|_, position| *position < end);
        self.rebuild_prompt_state();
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
        let mut escaped_title = String::new();
        push_html_escaped(&mut escaped_title, title);
        let mut out = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title>\
<style>body{{font-family:ui-sans-serif,system-ui,sans-serif;max-width:860px;margin:2rem auto;padding:0 1rem;background:#111;color:#eee}} \
pre{{background:#1b1b1f;padding:0.8rem;border-radius:6px;overflow:auto}} \
.user{{background:#1c2430;padding:0.8rem 1rem;border-radius:8px;margin:1rem 0}} \
.thought{{color:#9aa;font-style:italic}} .tool{{color:#aab;font-size:0.9rem}}</style></head><body><h1>{}</h1>\n",
            escaped_title, escaped_title,
        );
        for item in &self.items {
            match item {
                Item::User(text) => {
                    out.push_str("<div class=\"user\"><strong>User</strong><pre>");
                    push_html_escaped(&mut out, text);
                    out.push_str("</pre></div>\n");
                }
                Item::Assistant(text) => {
                    out.push_str("<div class=\"assistant\"><pre>");
                    push_html_escaped(&mut out, text);
                    out.push_str("</pre></div>\n");
                }
                Item::Thought(text) => {
                    out.push_str("<p class=\"thought\">Thinking: ");
                    push_html_escaped(&mut out, text);
                    out.push_str("</p>\n");
                }
                Item::Review(result) => {
                    out.push_str("<div class=\"review\"><h2>Review</h2><pre>");
                    push_html_escaped(&mut out, &review_export_text(result));
                    out.push_str("</pre></div>\n");
                }
                Item::Tool(call) => {
                    out.push_str("<p class=\"tool\">Tool: ");
                    push_html_escaped(&mut out, &call.title);
                    write!(out, " ({:?})</p>", call.status)
                        .expect("writing to a string cannot fail");
                    out.push('\n');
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
                    out.push_str("<pre>");
                    out.push_str(prefix);
                    out.push(' ');
                    push_html_escaped(&mut out, command);
                    out.push('\n');
                    push_html_escaped(&mut out, output);
                    out.push_str("\n[exit ");
                    write!(out, "{exit_code:?}").expect("writing to a string cannot fail");
                    out.push_str("]</pre>\n");
                }
                Item::Compacted { summary, .. } => {
                    out.push_str("<hr><p><em>Compacted: ");
                    push_html_escaped(&mut out, summary);
                    out.push_str("</em></p><hr>\n");
                }
                Item::Error(err) => {
                    out.push_str("<p><strong>Error:</strong> ");
                    push_html_escaped(&mut out, &err.message);
                    out.push_str("</p>\n");
                }
                _ => {}
            }
        }
        out.push_str("</body></html>\n");
        out
    }

    pub fn write_jsonl_with_cwd<W: std::io::Write>(
        &self,
        mut writer: W,
        title: &str,
        cwd: Option<&std::path::Path>,
    ) -> std::io::Result<()> {
        let header = serde_json::json!({
            "cwd": cwd.map(|path| path.to_string_lossy()),
            "title": title,
            "type": "session",
        });
        serde_json::to_writer(&mut writer, &header)?;
        writer.write_all(b"\n")?;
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
                    "command": command,
                    "exit_code": exit_code,
                    "local_only": local_only,
                    "output": output,
                    "role": "shell",
                    "verification": verification,
                }),
                Item::Compacted {
                    summary,
                    before_tokens,
                    after_tokens,
                } => serde_json::json!({
                    "after_tokens": after_tokens,
                    "before_tokens": before_tokens,
                    "role": "compacted",
                    "summary": summary,
                }),
                Item::StatusNote(note) => serde_json::json!({ "role": "note", "text": note }),
                _ => continue,
            };
            serde_json::to_writer(&mut writer, &value)?;
            writer.write_all(b"\n")?;
        }
        writer.flush()
    }

    pub fn to_jsonl_with_cwd(&self, title: &str, cwd: Option<&std::path::Path>) -> String {
        let mut bytes = Vec::new();
        self.write_jsonl_with_cwd(&mut bytes, title, cwd)
            .expect("writing transcript JSONL to memory cannot fail");
        String::from_utf8(bytes).expect("transcript JSONL is UTF-8")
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
        let text_bytes: usize = self
            .items
            .iter()
            .map(|item| match item {
                Item::User(text) | Item::Assistant(text) | Item::Thought(text) => text.len() + 24,
                Item::Shell {
                    command, output, ..
                } => command.len() + output.len() + 48,
                Item::Compacted { summary, .. } => summary.len() + 32,
                Item::StatusNote(note) => note.len() + 8,
                Item::Error(error) => error.message.len() + 24,
                _ => 64,
            })
            .sum();
        let mut out = String::with_capacity(title.len() + text_bytes + 4);
        out.push('#');
        out.push(' ');
        out.push_str(title);
        out.push_str("\n\n");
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
                    out.push_str("```sh\n$ ");
                    out.push_str(command);
                    out.push('\n');
                    out.push_str(output);
                    out.push_str("\n```\nExit: ");
                    write!(out, "{exit_code:?}").expect("writing to a string cannot fail");
                    out.push_str("\n\n");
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

    pub fn pending_prompt(&self) -> Option<PendingPrompt> {
        if !self.prompt_state.any_open() {
            return None;
        }
        for item in self.items.iter().rev() {
            match item {
                Item::Permission(prompt) if prompt.answer.is_none() => {
                    return Some(PendingPrompt::Permission);
                }
                Item::Question(prompt) if prompt.answers.is_none() => {
                    return Some(PendingPrompt::Input);
                }
                Item::PlanProposal(proposal) if proposal.decision.is_none() => {
                    return Some(PendingPrompt::Input);
                }
                Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn pending_permission(&self) -> Option<&PermissionPrompt> {
        if !self.prompt_state.open(PromptState::PERMISSION) {
            return None;
        }
        for item in self.items.iter().rev() {
            match item {
                Item::Permission(prompt) if prompt.answer.is_none() => return Some(prompt),
                Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn answer_permission(&mut self, request: &RequestId, option: &str) {
        self.answer_permission_owned(request, option.to_owned());
    }

    fn answer_permission_owned(&mut self, request: &RequestId, option: String) {
        if let Some(index) = self.request_positions.get(request).copied()
            && let Some(Item::Permission(prompt)) = self.items.get_mut(index)
            && prompt.id == *request
        {
            if prompt.answer.as_deref() == Some(option.as_str()) {
                return;
            }
            let was_open = prompt.answer.is_none();
            prompt.answer = Some(option);
            if was_open {
                self.prompt_state.close(PromptState::PERMISSION);
            }
            self.revision += 1;
            return;
        }
        for item in self.items.iter_mut().rev() {
            if let Item::Permission(prompt) = item
                && prompt.id == *request
            {
                if prompt.answer.as_deref() == Some(option.as_str()) {
                    return;
                }
                let was_open = prompt.answer.is_none();
                prompt.answer = Some(option);
                if was_open {
                    self.prompt_state.close(PromptState::PERMISSION);
                }
                self.revision += 1;
                return;
            }
        }
    }

    pub fn pending_question(&self) -> Option<&QuestionPrompt> {
        if !self.prompt_state.open(PromptState::QUESTION) {
            return None;
        }
        for item in self.items.iter().rev() {
            match item {
                Item::Question(prompt) if prompt.answers.is_none() => return Some(prompt),
                Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn answer_question(&mut self, request: &RequestId, answers: QuestionAnswers) {
        if let Some(index) = self.request_positions.get(request).copied()
            && let Some(Item::Question(prompt)) = self.items.get_mut(index)
            && prompt.id == *request
        {
            if prompt.answers.as_ref() == Some(&answers) {
                return;
            }
            let was_open = prompt.answers.is_none();
            prompt.answers = Some(answers);
            if was_open {
                self.prompt_state.close(PromptState::QUESTION);
            }
            self.revision += 1;
            return;
        }
        for item in self.items.iter_mut().rev() {
            if let Item::Question(prompt) = item
                && prompt.id == *request
            {
                if prompt.answers.as_ref() == Some(&answers) {
                    return;
                }
                let was_open = prompt.answers.is_none();
                prompt.answers = Some(answers);
                if was_open {
                    self.prompt_state.close(PromptState::QUESTION);
                }
                self.revision += 1;
                return;
            }
        }
    }

    pub fn pending_plan(&self) -> Option<&PlanProposalItem> {
        if !self.prompt_state.open(PromptState::PLAN) {
            return None;
        }
        for item in self.items.iter().rev() {
            match item {
                Item::PlanProposal(proposal) if proposal.decision.is_none() => {
                    return Some(proposal);
                }
                Item::TurnEnd(_) | Item::Error(_) | Item::User(_) => {
                    return None;
                }
                _ => {}
            }
        }
        None
    }

    pub fn last_error(&self) -> Option<&ProviderError> {
        self.items.iter().rev().find_map(|item| match item {
            Item::Error(error) => Some(error),
            _ => None,
        })
    }

    pub fn last_stop(&self) -> Option<StopReason> {
        for item in self.items.iter().rev() {
            match item {
                Item::TurnEnd(reason) => return Some(*reason),
                Item::User(_) => return None,
                _ => {}
            }
        }
        None
    }

    pub fn answer_plan(&mut self, request: &RequestId, decision: PlanDecision) {
        for item in self.items.iter_mut().rev() {
            if let Item::PlanProposal(proposal) = item
                && proposal.proposal.id == *request
            {
                if proposal.decision.is_some() {
                    return;
                }
                proposal.decision = Some(decision);
                self.prompt_state.close(PromptState::PLAN);
                self.revision += 1;
                return;
            }
        }
    }

    fn apply_tool_update(call: &mut ToolCall, update: &ToolUpdate) {
        if let Some(status) = update.status {
            call.status = status;
        }
        if let Some(title) = &update.title {
            call.title = title.clone();
        }
        if let Some(content) = &update.content {
            call.content = content.clone();
        }
    }

    fn remember_tool_update(&mut self, update: ToolUpdate) {
        let ToolUpdate {
            id,
            status,
            title,
            content,
        } = update;
        match self.orphan_tool_updates.entry(id.clone()) {
            hashbrown::hash_map::Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                if status.is_some() {
                    existing.status = status;
                }
                if title.is_some() {
                    existing.title = title;
                }
                if content.is_some() {
                    existing.content = content;
                }
            }
            hashbrown::hash_map::Entry::Vacant(entry) => {
                entry.insert(ToolUpdate {
                    id,
                    status,
                    title,
                    content,
                });
            }
        }
    }

    pub(crate) fn take_orphan_tool_updates(&mut self) -> Vec<ToolUpdate> {
        self.orphan_tool_updates
            .drain()
            .map(|(_, update)| update)
            .collect()
    }

    pub(crate) fn absorb_orphan_tool_update(
        &mut self,
        update: ToolUpdate,
        incoming_is_older: bool,
    ) {
        if let Some(call) = self.tool_mut(&update.id) {
            if !incoming_is_older {
                Self::apply_tool_update(call, &update);
                self.revision += 1;
            }
            return;
        }
        match self.orphan_tool_updates.entry(update.id.clone()) {
            hashbrown::hash_map::Entry::Occupied(mut entry) => {
                let existing = entry.get_mut();
                if incoming_is_older {
                    if existing.status.is_none() {
                        existing.status = update.status;
                    }
                    if existing.title.is_none() {
                        existing.title = update.title;
                    }
                    if existing.content.is_none() {
                        existing.content = update.content;
                    }
                } else {
                    if update.status.is_some() {
                        existing.status = update.status;
                    }
                    if update.title.is_some() {
                        existing.title = update.title;
                    }
                    if update.content.is_some() {
                        existing.content = update.content;
                    }
                }
            }
            hashbrown::hash_map::Entry::Vacant(entry) => {
                entry.insert(update);
            }
        }
    }

    fn merge_orphan_tool_update(&mut self, call: &mut ToolCall) {
        if let Some(update) = self.orphan_tool_updates.remove(&call.id) {
            Self::apply_tool_update(call, &update);
        }
    }

    fn merge_orphan_tool_updates(&mut self, items: &mut [Item]) {
        for item in items {
            if let Item::Tool(call) = item {
                self.merge_orphan_tool_update(call);
            }
        }
    }

    fn tool_mut(&mut self, id: &ToolCallId) -> Option<&mut ToolCall> {
        self.items.iter_mut().rev().find_map(|item| match item {
            Item::Tool(call) if call.id == *id => Some(call),
            _ => None,
        })
    }

    fn subagent_mut(&mut self, id: &str) -> Option<&mut SubagentInfo> {
        self.items.iter_mut().rev().find_map(|item| match item {
            Item::Subagent(info) if info.id == id => Some(info),
            _ => None,
        })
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
    work_visibility: WorkVisibility,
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
struct SearchMatchesCache {
    query: String,
    middle: Weak<Vec<render::Row>>,
    prefix: Vec<String>,
    suffix: Vec<String>,
    matches: Arc<Vec<usize>>,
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

#[derive(Clone, Debug)]
struct MarkdownCacheEntry {
    entry: MarkdownEntry,
    cost: usize,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MarkdownCache {
    entries: HashMap<(u64, usize), MarkdownCacheEntry>,
    order: VecDeque<(u64, usize)>,
    bytes: usize,
}

fn markdown_entry_cost(entry: &MarkdownEntry) -> usize {
    entry
        .source
        .len()
        .saturating_add(render::rows_cost(&entry.rows))
        .saturating_add(render::theme_cost(&entry.theme))
        .saturating_add(32)
}

impl MarkdownCache {
    const LIMIT: usize = 256;
    const BYTE_LIMIT: usize = 4 * 1024 * 1024;

    fn lookup(&mut self, key: (u64, usize), theme: &Theme, width: u16) -> Option<MarkdownEntry> {
        let entry = self
            .entries
            .get(&key)
            .filter(|entry| entry.entry.theme == *theme && entry.entry.width == width)
            .map(|entry| entry.entry.clone())?;
        self.touch(key);
        Some(entry)
    }

    fn take(&mut self, key: (u64, usize), theme: &Theme, width: u16) -> Option<MarkdownEntry> {
        if !self
            .entries
            .get(&key)
            .is_some_and(|entry| entry.entry.theme == *theme && entry.entry.width == width)
        {
            return None;
        }
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
        let entry = self.entries.remove(&key)?;
        self.bytes = self.bytes.saturating_sub(entry.cost);
        Some(entry.entry)
    }

    fn insert(&mut self, key: (u64, usize), entry: MarkdownEntry) {
        let cost = markdown_entry_cost(&entry);
        if cost > Self::BYTE_LIMIT {
            if let Some(old) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(old.cost);
                if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
                    self.order.remove(position);
                }
            }
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.cost);
        }
        self.bytes += cost;
        self.entries.insert(key, MarkdownCacheEntry { entry, cost });
        self.touch(key);
        while self.entries.len() > Self::LIMIT || self.bytes > Self::BYTE_LIMIT {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(entry) = self.entries.remove(&oldest) {
                    self.bytes = self.bytes.saturating_sub(entry.cost);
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
    search_matches_cache: RefCell<Option<SearchMatchesCache>>,
    pub(super) markdown_cache: RefCell<MarkdownCache>,
    markdown_block_cache: RefCell<MarkdownBlockCache>,
    pub(super) math_cache: RefCell<MathCache>,
    pub(super) mermaid_cache: RefCell<MermaidCache>,
    pub(super) code_cache: RefCell<CodeCache>,
    expanded: HashSet<Fold>,
    selected: Option<Fold>,
    verbose: bool,
    work_visibility: WorkVisibility,
    show_thinking: bool,
    raw_output: bool,
    open_at_last_message: bool,
    open_at_last_pending: bool,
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
            search_matches_cache: RefCell::new(None),
            markdown_cache: RefCell::new(MarkdownCache::default()),
            markdown_block_cache: RefCell::new(HashMap::new()),
            math_cache: RefCell::new(HashMap::new()),
            mermaid_cache: RefCell::new(HashMap::new()),
            code_cache: RefCell::new(HashMap::new()),
            expanded: HashSet::new(),
            selected: None,
            verbose: false,
            work_visibility: WorkVisibility::ShowAll,
            show_thinking: true,
            raw_output: false,
            open_at_last_message: false,
            open_at_last_pending: false,
            cleared_from: 0,
            search: None,
            selection: None,
        }
    }
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.verbose = prefs.verbose_transcript;
    state.work_visibility = prefs.work_visibility;
    state.show_thinking = prefs.show_thinking;
    state.raw_output = prefs.raw_output;
    state.open_at_last_message = prefs.open_at_last_message;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.verbose_transcript = state.verbose;
    prefs.work_visibility = state.work_visibility;
    prefs.show_thinking = state.show_thinking;
    prefs.raw_output = state.raw_output;
    prefs.open_at_last_message = state.open_at_last_message;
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
    HistoryLoaded,
    HistoryPrepended,
    LayoutSettled,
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
            "transcript.openAtLastMessage",
            "Transcript: toggle opening chats at the last prompt",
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
            "transcript.workVisibility",
            "Transcript: cycle tool call visibility",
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
                && cache.key.work_visibility == state.work_visibility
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
        work_visibility: state.work_visibility,
        show_thinking: state.show_thinking,
        cleared_from: state.cleared_from,
    };
    let previous = state.rows_cache.borrow_mut().take();
    let scan_from = previous
        .as_ref()
        .filter(|cache| {
            cache.key.session == active
                && cache.key.generation == transcript.generation
                && cache.stable_items <= transcript.items.len()
        })
        .map_or(0, |cache| cache.stable_items);
    let stable_items = scan_from
        + transcript.items[scan_from..]
            .iter()
            .rposition(|item| matches!(item, Item::TurnEnd(_)))
            .map_or(0, |index| index + 1);
    let mut start_item = 0;
    let mut initial = Vec::new();
    if let Some(cache) = previous.filter(|cache| {
        cache.key.session == key.session
            && cache.key.generation == key.generation
            && cache.key.width == key.width
            && cache.key.theme == key.theme
            && cache.key.expanded == key.expanded
            && cache.key.verbose == key.verbose
            && cache.key.work_visibility == key.work_visibility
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

fn find_row_sequence(rows: &[render::Row], sample: &[Arc<Line<'static>>]) -> Option<usize> {
    if sample.is_empty() || rows.len() < sample.len() {
        return None;
    }
    rows.windows(sample.len()).position(|window| {
        window
            .iter()
            .zip(sample)
            .all(|(row, line)| row.line.as_ref() == line.as_ref())
    })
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
    state.open_at_last_pending = false;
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

fn row_text(row: &render::Row) -> Cow<'_, str> {
    if row.line.spans.len() == 1 {
        Cow::Borrowed(row.line.spans[0].content.as_ref())
    } else {
        Cow::Owned(row.line.to_string())
    }
}

/// `needle` must already be folded with [`fold_search_text`].
fn contains_case_insensitive(haystack: &str, needle: &str) -> bool {
    if !haystack.is_ascii() || !needle.is_ascii() {
        return fold_search_text(haystack).contains(&fold_search_text(needle));
    }
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    let first = first.to_ascii_lowercase();
    let first_upper = first.to_ascii_uppercase();
    let mut offset = 0;
    while offset + needle.len() <= haystack.len() {
        let end = haystack.len() - needle.len() + 1;
        let Some(position) = memchr::memchr2(first, first_upper, &haystack[offset..end]) else {
            return false;
        };
        let start = offset + position;
        if haystack[start + 1..start + needle.len()].eq_ignore_ascii_case(rest) {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn search_matches(
    cache: &RefCell<Option<SearchMatchesCache>>,
    rows: &Rows,
    query: &str,
) -> Arc<Vec<usize>> {
    let needle = fold_search_text(query.trim());
    if needle.is_empty() {
        cache.borrow_mut().take();
        return Arc::new(Vec::new());
    }
    let prefix: Vec<_> = rows.prefix.iter().map(|row| row.line.to_string()).collect();
    let suffix: Vec<_> = rows.suffix.iter().map(|row| row.line.to_string()).collect();
    let previous = cache
        .borrow()
        .as_ref()
        .filter(|cached| {
            cached.prefix == prefix
                && cached.suffix == suffix
                && cached
                    .middle
                    .upgrade()
                    .is_some_and(|middle| Arc::ptr_eq(&middle, &rows.middle))
        })
        .map(|cached| (cached.query.clone(), Arc::clone(&cached.matches)));
    if let Some((query, matches)) = &previous
        && query == &needle
    {
        return Arc::clone(matches);
    }
    let matches_row = |row: &render::Row| contains_case_insensitive(&row_text(row), &needle);
    let matches = Arc::new(
        if let Some((query, previous)) = previous
            && needle.starts_with(&query)
        {
            previous
                .iter()
                .copied()
                .filter(|&index| rows.get(index).is_some_and(matches_row))
                .collect()
        } else {
            rows.iter()
                .enumerate()
                .filter_map(|(index, row)| matches_row(row).then_some(index))
                .collect()
        },
    );
    *cache.borrow_mut() = Some(SearchMatchesCache {
        query: needle,
        middle: Arc::downgrade(&rows.middle),
        prefix,
        suffix,
        matches: Arc::clone(&matches),
    });
    matches
}

fn jump_to_match(state: &mut State, rows: &Rows, height: u16) {
    state.open_at_last_pending = false;
    let Some(search) = &mut state.search else {
        return;
    };
    let matches = search_matches(&state.search_matches_cache, rows, &search.query);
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

fn load_earlier(cx: &UpdateCx) -> Vec<Action> {
    let Some(session) = cx.active else {
        return Vec::new();
    };
    if cx.active_transcript().is_none()
        || cx.history_complete.contains(&session)
        || cx.history_loading.contains(&session)
    {
        return Vec::new();
    }
    let (command, slow) = match (
        cx.model.history_base_seq(session),
        cx.model.history_cursor(session),
    ) {
        (Some(before_seq), Some(after)) if before_seq > 0 => (
            EngineCommand::SyncBefore {
                session,
                before_seq,
                after,
                limit: HISTORY_SYNC_CHUNK,
                tool_content: true,
                complete: false,
            },
            false,
        ),
        _ => (EngineCommand::LoadHistoryComplete { session }, true),
    };
    let mut actions = vec![Action::Effect(Effect::Engine(command))];
    if slow {
        actions.push(Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Loading earlier chat history…".into(),
        }));
    }
    actions
}

fn position_at_last_prompt(state: &mut State, cx: &UpdateCx, provisional: bool) -> Vec<Action> {
    let area = body(cx.layout.transcript, cx.focus, state.raw_output);
    let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
    if let Some(index) = (0..rows.len())
        .rev()
        .find(|index| rows.get(*index).is_some_and(|row| row.user_marker))
    {
        state.top = Some(index);
        let synchronizing = cx
            .active
            .is_some_and(|session| cx.model.forward_syncing(session));
        state.open_at_last_pending = provisional || synchronizing;
        Vec::new()
    } else {
        state.open_at_last_pending = true;
        load_earlier(cx)
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::SessionChanged => {
            state.top = None;
            state.expanded.clear();
            state.selected = None;
            state.cleared_from = 0;
            state.search = None;
            state.search_matches_cache.borrow_mut().take();
            state.selection = None;
            state.open_at_last_pending = false;
            if state.open_at_last_message {
                return position_at_last_prompt(state, cx, true);
            }
        }
        Msg::Follow => {
            state.top = None;
            state.selected = None;
            state.open_at_last_pending = false;
        }
        Msg::HistoryLoaded | Msg::LayoutSettled => {
            if state.open_at_last_pending {
                return position_at_last_prompt(state, cx, false);
            }
        }
        Msg::HistoryPrepended => {
            let before = state.rows_cache.borrow().as_ref().map(|cache| {
                let sample = cache
                    .rows
                    .iter()
                    .take(256)
                    .map(|row| Arc::clone(&row.line))
                    .collect::<Vec<_>>();
                (cache.rows.len(), sample)
            });
            let area = body(cx.layout.transcript, cx.focus, state.raw_output);
            let rows = all_rows(state, cx.model, cx.active, cx.keymap, cx.theme, area.width);
            if let Some((before_len, sample)) = before {
                let added = find_row_sequence(&rows.middle, &sample)
                    .unwrap_or_else(|| rows.middle.len().saturating_sub(before_len));
                if added > 0
                    && let Some(top) = state.top
                {
                    state.top = Some(top + added);
                }
            }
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
                        state.search_matches_cache.borrow_mut().take();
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
                        let count = state.search.as_ref().map_or(0, |s| {
                            search_matches(&state.search_matches_cache, &rows, &s.query).len()
                        });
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
                        let count = state.search.as_ref().map_or(0, |s| {
                            search_matches(&state.search_matches_cache, &rows, &s.query).len()
                        });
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
                    let count = state.search.as_ref().map_or(0, |s| {
                        search_matches(&state.search_matches_cache, &rows, &s.query).len()
                    });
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
                    state.search_matches_cache.borrow_mut().take();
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
            if command.id == "transcript.openAtLastMessage" {
                state.open_at_last_message = !state.open_at_last_message;
                let mut actions = if state.open_at_last_message {
                    position_at_last_prompt(state, cx, false)
                } else {
                    state.open_at_last_pending = false;
                    Vec::new()
                };
                actions.extend([
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: if state.open_at_last_message {
                            "Chats will open at your last prompt.".into()
                        } else {
                            "Chats will open at the latest output.".into()
                        },
                    }),
                ]);
                return actions;
            }
            let upward = matches!(
                command.id.as_str(),
                "transcript.scrollUp"
                    | "transcript.pageUp"
                    | "transcript.halfPageUp"
                    | "transcript.lineUp"
                    | "transcript.scrollToTop"
            );
            if command.id == "transcript.scrollToBottom" {
                state.top = None;
                state.selected = None;
                state.open_at_last_pending = false;
                return Vec::new();
            }
            if command.id == "transcript.clearView" {
                state.open_at_last_pending = false;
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
            if command.id == "transcript.workVisibility" {
                let arg = command
                    .arg
                    .as_deref()
                    .map(str::trim)
                    .filter(|arg| !arg.is_empty())
                    .map(str::to_ascii_lowercase);
                let next = match arg.as_deref() {
                    None => match state.work_visibility {
                        WorkVisibility::ShowAll => WorkVisibility::HideSuccessful,
                        WorkVisibility::HideSuccessful => WorkVisibility::HideAll,
                        WorkVisibility::HideAll => WorkVisibility::Zen,
                        WorkVisibility::Zen => WorkVisibility::ShowAll,
                    },
                    Some("show" | "show-all" | "all") => WorkVisibility::ShowAll,
                    Some("hide-successful" | "successful") => WorkVisibility::HideSuccessful,
                    Some("hide" | "hide-all" | "none") => WorkVisibility::HideAll,
                    Some("zen") => WorkVisibility::Zen,
                    Some(_) => {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Warning,
                            text: "Unknown work visibility; use show, hide-successful, hide-all, or zen.".into(),
                        })];
                    }
                };
                state.work_visibility = next;
                state.rows_cache.borrow_mut().take();
                let mode = match state.work_visibility {
                    WorkVisibility::ShowAll => "showing all tool calls",
                    WorkVisibility::HideSuccessful => "hiding successful tool calls",
                    WorkVisibility::HideAll => "hiding all tool calls",
                    WorkVisibility::Zen => "zen: hiding tool calls and intermediate replies",
                };
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: format!("Tool call visibility: {mode}."),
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
                state.open_at_last_pending = false;
                state.search_matches_cache.borrow_mut().take();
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
                    state.open_at_last_pending = false;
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
                    state.open_at_last_pending = false;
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
                    state.open_at_last_pending = false;
                }
                "transcript.toggle" => {
                    state.open_at_last_pending = false;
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
                    state.open_at_last_pending = false;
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
            if upward && state.top.is_some_and(|top| top <= usize::from(area.height)) {
                return load_earlier(cx);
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
            let start = buf.index_of(x, y);
            for (cell, &byte) in buf.content[start..start + count]
                .iter_mut()
                .zip(&content.as_bytes()[..count])
            {
                if cell.symbol().as_bytes() != [byte] {
                    cell.set_char(char::from(byte));
                }
                cell.set_style(style);
            }
            x += count as u16;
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
        .map(|s| search_matches(&state.search_matches_cache, &rows, &s.query))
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
    use crate::testing::{booted, press, render, type_text};
    use hl_core::{EngineEvent, PermissionKind, ReviewFinding, ReviewResult};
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
    fn optimized_line_drawing_matches_ratatui_at_an_offset() {
        let theme = Theme::dark();
        let line = ratatui::text::Line::from(vec![
            ratatui::text::Span::styled("ab", theme.fg(Role::Text)),
            ratatui::text::Span::raw(" │ "),
            ratatui::text::Span::styled("clipped at the edge", theme.fg(Role::Accent)),
        ]);
        let area = Rect::new(2, 1, 12, 3);
        let mut expected = Buffer::empty(area);
        let mut actual = Buffer::empty(area);
        expected.set_string(2, 2, "old content!", theme.fg(Role::TextMuted));
        actual.set_string(2, 2, "old content!", theme.fg(Role::TextMuted));
        expected.set_line(5, 2, &line, 20);
        set_line(&mut actual, 5, 2, &line, 20);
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

    #[test]
    fn prepended_history_preserves_the_viewport() {
        let mut state = booted(100, 30);
        let session = state.model.active.expect("active session");
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("newer question".into()),
                    AgentEvent::TextDelta("newer answer".into()),
                ],
                complete: false,
                base_seq: 0,
                next_seq: 0,
                cursor_hash: 0,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
        render(&state);
        dispatch(
            &mut state,
            Action::Command(Command::new("transcript.scrollToTop")),
        );
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("older question".into()),
                    AgentEvent::TextDelta("older answer\nwith another row".into()),
                    AgentEvent::UserMessage("newer question".into()),
                    AgentEvent::TextDelta("newer answer".into()),
                ],
                complete: true,
                base_seq: 0,
                next_seq: 0,
                cursor_hash: 0,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
        assert!(state.transcript.top.unwrap_or_default() > 0);
    }

    #[test]
    fn prepended_history_does_not_count_appended_rows_when_preserving_the_viewport() {
        let mut state = booted(100, 30);
        let session = state.model.active.expect("active session");
        let newer_answer = (0..40)
            .map(|line| format!("newer answer row {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("newer question".into()),
                    AgentEvent::TextDelta(newer_answer.clone()),
                    AgentEvent::TurnEnded(StopReason::EndTurn),
                ],
                complete: false,
                base_seq: 0,
                next_seq: 0,
                cursor_hash: 0,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
        render(&state);
        dispatch(
            &mut state,
            Action::Command(Command::new("transcript.scrollToTop")),
        );
        render(&state);
        let (before_len, sample) = {
            let cache = state.transcript.rows_cache.borrow();
            let cache = cache.as_ref().expect("rendered transcript rows");
            (
                cache.rows.len(),
                cache
                    .rows
                    .iter()
                    .take(256)
                    .map(|row| Arc::clone(&row.line))
                    .collect::<Vec<_>>(),
            )
        };
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("older question".into()),
                    AgentEvent::TextDelta("older answer\nwith another row".into()),
                    AgentEvent::TurnEnded(StopReason::EndTurn),
                    AgentEvent::UserMessage("newer question".into()),
                    AgentEvent::TextDelta(newer_answer),
                    AgentEvent::TurnEnded(StopReason::EndTurn),
                    AgentEvent::UserMessage("latest question".into()),
                    AgentEvent::TextDelta("latest answer\nwith appended rows".into()),
                    AgentEvent::TurnEnded(StopReason::EndTurn),
                ],
                complete: true,
                base_seq: 0,
                next_seq: 0,
                cursor_hash: 0,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
        render(&state);
        let cache = state.transcript.rows_cache.borrow();
        let rows = &cache.as_ref().expect("rendered transcript rows").rows;
        let prepended_rows = find_row_sequence(rows, &sample).expect("old rows after prepending");
        assert_eq!(state.transcript.top, Some(prepended_rows));
        assert!(prepended_rows < rows.len() - before_len);
    }

    fn replay(events: &[AgentEvent]) -> Transcript {
        let mut transcript = Transcript::default();
        for event in events {
            transcript.apply(event);
        }
        transcript
    }

    #[test]
    fn prepending_a_tool_call_restores_its_orphaned_output() {
        let id = ToolCallId::new("orphaned-tool");
        let mut transcript = Transcript::default();
        transcript.apply_owned(AgentEvent::ToolUpdate(ToolUpdate {
            id: id.clone(),
            status: Some(ToolStatus::Completed),
            title: Some("finished command".into()),
            content: Some(vec![ToolContent::Text("captured output".into())]),
        }));
        assert!(transcript.items.is_empty());

        transcript.prepend_items(vec![Item::Tool(ToolCall {
            id,
            kind: hl_core::ToolKind::Execute,
            title: "run command".into(),
            status: ToolStatus::InProgress,
            content: Vec::new(),
        })]);

        let Some(Item::Tool(call)) = transcript.items.first() else {
            panic!("missing prepended tool call");
        };
        assert_eq!(call.status, ToolStatus::Completed);
        assert_eq!(call.title, "finished command");
        assert_eq!(
            call.content,
            vec![ToolContent::Text("captured output".into())]
        );
    }

    #[test]
    fn absorbing_a_newer_orphaned_update_invalidates_the_transcript() {
        let id = ToolCallId::new("cached-tool");
        let mut transcript = Transcript::default();
        transcript.apply_owned(AgentEvent::ToolCall(ToolCall {
            id: id.clone(),
            kind: hl_core::ToolKind::Execute,
            title: "run command".into(),
            status: ToolStatus::InProgress,
            content: Vec::new(),
        }));
        let revision = transcript.revision;
        transcript.absorb_orphan_tool_update(
            ToolUpdate {
                id,
                status: Some(ToolStatus::Completed),
                title: None,
                content: Some(vec![ToolContent::Text("new output".into())]),
            },
            false,
        );
        assert!(transcript.revision > revision);
        let Some(Item::Tool(call)) = transcript.items.first() else {
            panic!("missing tool call");
        };
        assert_eq!(call.status, ToolStatus::Completed);
        assert_eq!(call.content, vec![ToolContent::Text("new output".into())]);
    }

    #[test]
    fn newer_orphaned_updates_take_precedence_except_during_backfill() {
        let id = ToolCallId::new("merged-tool");
        let older = ToolUpdate {
            id: id.clone(),
            status: Some(ToolStatus::InProgress),
            title: Some("older".into()),
            content: Some(vec![ToolContent::Text("older output".into())]),
        };
        let newer = ToolUpdate {
            id,
            status: Some(ToolStatus::Completed),
            title: Some("newer".into()),
            content: Some(vec![ToolContent::Text("newer output".into())]),
        };

        let mut backfill = Transcript::default();
        backfill.absorb_orphan_tool_update(newer.clone(), false);
        backfill.absorb_orphan_tool_update(older.clone(), true);
        let cached = backfill.orphan_tool_updates.values().next().unwrap();
        assert_eq!(cached.status, Some(ToolStatus::Completed));
        assert_eq!(cached.title.as_deref(), Some("newer"));

        let mut snapshot = Transcript::default();
        snapshot.absorb_orphan_tool_update(older, true);
        snapshot.absorb_orphan_tool_update(newer, false);
        let cached = snapshot.orphan_tool_updates.values().next().unwrap();
        assert_eq!(cached.status, Some(ToolStatus::Completed));
        assert_eq!(cached.title.as_deref(), Some("newer"));
    }

    #[test]
    fn owned_application_matches_borrowed_application() {
        let id = hl_core::ToolCallId::new("tool");
        let events = vec![
            AgentEvent::ToolCall(hl_core::ToolCall {
                id: id.clone(),
                kind: hl_core::ToolKind::Execute,
                title: "command".into(),
                status: hl_core::ToolStatus::InProgress,
                content: Vec::new(),
            }),
            AgentEvent::ToolUpdate(hl_core::ToolUpdate {
                id,
                status: Some(hl_core::ToolStatus::Completed),
                title: Some("finished".into()),
                content: Some(vec![hl_core::ToolContent::Text("output".into())]),
            }),
            AgentEvent::ShellOutput {
                command: "echo hi".into(),
                output: "hi".into(),
                exit_code: Some(0),
                local_only: false,
                verification: true,
            },
            AgentEvent::StatusNote("note".into()),
        ];
        let mut borrowed = Transcript::default();
        for event in &events {
            borrowed.apply(event);
        }
        let mut owned = Transcript::default();
        for event in events {
            owned.apply_owned(event);
        }
        assert_eq!(owned, borrowed);
    }

    fn benchmark_transcript(item_count: usize, question_at: usize) -> Transcript {
        let mut transcript = Transcript::default();
        for index in 0..item_count {
            if index == question_at {
                transcript.push_prompt_item(Item::Question(QuestionPrompt {
                    id: RequestId::new("bench-question"),
                    title: "Pick".into(),
                    questions: Vec::new(),
                    answers: None,
                }));
            } else {
                transcript
                    .items
                    .push(Item::StatusNote(format!("filler {index}")));
            }
        }
        transcript
    }

    fn answer_question_reverse_scan(
        items: &mut [Item],
        request: &RequestId,
        answers: &QuestionAnswers,
    ) {
        for item in items.iter_mut().rev() {
            if let Item::Question(prompt) = item
                && prompt.id == *request
            {
                prompt.answers = Some(answers.clone());
                return;
            }
        }
    }

    fn answer_question_forward_scan(
        items: &mut [Item],
        request: &RequestId,
        answers: &QuestionAnswers,
    ) {
        for item in items {
            if let Item::Question(prompt) = item
                && prompt.id == *request
            {
                prompt.answers = Some(answers.clone());
            }
        }
    }

    fn legacy_pending_prompt_scan(items: &[Item]) -> bool {
        for item in items.iter().rev() {
            match item {
                Item::Permission(prompt) if prompt.answer.is_none() => return true,
                Item::Question(prompt) if prompt.answers.is_none() => return true,
                Item::PlanProposal(proposal) if proposal.decision.is_none() => return true,
                Item::Permission(_)
                | Item::Question(_)
                | Item::PlanProposal(_)
                | Item::TurnEnd(_)
                | Item::Error(_)
                | Item::User(_) => return false,
                _ => {}
            }
        }
        false
    }

    #[test]
    #[ignore = "manual transcript performance benchmark"]
    fn benchmark_atomic_resolution_application() {
        use std::time::Instant;

        let answers: QuestionAnswers =
            vec![("Strategy".into(), "Exponential backoff".into())].into();
        let request = RequestId::new("bench-question");
        let mut rows = Vec::new();
        for item_count in [100, 1_000, 10_000, 50_000] {
            for (position, question_at) in [
                ("start", 0),
                ("middle", item_count / 2),
                ("end", item_count - 1),
            ] {
                let iterations = (20_000_000usize / item_count).clamp(20, 20_000);
                let mut transcript = benchmark_transcript(item_count, question_at);
                let started = Instant::now();
                for _ in 0..iterations {
                    if let Some(index) = transcript.request_positions.get(&request).copied()
                        && let Some(Item::Question(prompt)) = transcript.items.get_mut(index)
                    {
                        prompt.answers = None;
                    }
                    transcript.answer_question(&request, answers.clone());
                }
                std::hint::black_box(&mut transcript);
                let indexed_ns = started.elapsed().as_nanos() as f64 / iterations as f64;

                let duplicate = AgentEvent::QuestionResolved {
                    id: request.clone(),
                    answers: answers.clone(),
                };
                let started = Instant::now();
                for _ in 0..iterations {
                    if let Some(index) = transcript.request_positions.get(&request).copied()
                        && let Some(Item::Question(prompt)) = transcript.items.get_mut(index)
                    {
                        prompt.answers = None;
                    }
                    std::hint::black_box(&mut transcript).apply(&duplicate);
                }
                std::hint::black_box(&mut transcript);
                let indexed_apply_ns = started.elapsed().as_nanos() as f64 / iterations as f64;

                let started = Instant::now();
                for _ in 0..iterations {
                    std::hint::black_box(&mut transcript).apply(&duplicate);
                }
                std::hint::black_box(&mut transcript);
                let duplicate_ns = started.elapsed().as_nanos() as f64 / iterations as f64;

                let started = Instant::now();
                for _ in 0..iterations {
                    answer_question_reverse_scan(&mut transcript.items, &request, &answers);
                }
                std::hint::black_box(&mut transcript);
                let reverse_ns = started.elapsed().as_nanos() as f64 / iterations as f64;

                let started = Instant::now();
                for _ in 0..iterations {
                    answer_question_forward_scan(&mut transcript.items, &request, &answers);
                }
                std::hint::black_box(&mut transcript);
                let forward_ns = started.elapsed().as_nanos() as f64 / iterations as f64;
                rows.push(serde_json::json!({
                    "transcript_items": item_count,
                    "question_position": position,
                    "iterations": iterations,
                    "forward_scan_ns_per_resolution": forward_ns,
                    "reverse_scan_ns_per_resolution": reverse_ns,
                    "indexed_lookup_ns_per_resolution": indexed_ns,
                    "indexed_apply_ns_per_resolution": indexed_apply_ns,
                    "duplicate_resolution_ns": duplicate_ns,
                    "forward_to_indexed_speedup": forward_ns / indexed_ns,
                    "reverse_to_indexed_speedup": reverse_ns / indexed_ns,
                }));
            }
        }
        let mut pending_rows = Vec::new();
        for item_count in [100, 1_000, 10_000, 50_000] {
            let iterations = (20_000_000usize / item_count).clamp(20, 20_000);
            let transcripts = (0..4)
                .map(|_| benchmark_transcript(item_count, usize::MAX))
                .collect::<Vec<_>>();
            let started = Instant::now();
            for index in 0..iterations {
                let transcript = std::hint::black_box(&transcripts[index % transcripts.len()]);
                std::hint::black_box(transcript.pending_prompt());
            }
            let counted_ns = started.elapsed().as_nanos() as f64 / iterations as f64;
            let started = Instant::now();
            for index in 0..iterations {
                let items =
                    std::hint::black_box(transcripts[index % transcripts.len()].items.as_slice());
                std::hint::black_box(legacy_pending_prompt_scan(items));
            }
            let scan_ns = started.elapsed().as_nanos() as f64 / iterations as f64;
            pending_rows.push(serde_json::json!({
                "transcript_items": item_count,
                "iterations": iterations,
                "legacy_scan_ns_per_pending_lookup": scan_ns,
                "prompt_state_ns_per_pending_lookup": counted_ns,
                "scan_to_prompt_state_speedup": scan_ns / counted_ns,
            }));
        }
        let report = serde_json::json!({
            "workload": "apply a shared question-resolution event to a transcript",
            "note": "forward_scan is the pre-optimization production algorithm; reverse_scan is the best simpler early-exit alternative; positions cover worst, middle, and best cases to avoid overfitting; indexed_lookup uses the production indexed answer helper; indexed_apply conservatively includes reopening the prompt before each complete event application",
            "rows": rows,
            "pending_lookup_rows": pending_rows,
        });
        let path = "/tmp/hyperlattice-atomic-resolution-transcript-benchmark.json";
        std::fs::write(
            path,
            format!("{}\n", serde_json::to_string_pretty(&report).unwrap()),
        )
        .unwrap();
        println!(
            "transcript benchmark written to {path}\n{}",
            serde_json::to_string_pretty(&report).unwrap()
        );
    }

    #[test]
    fn prompt_resolution_lookup_survives_prepended_history() {
        let mut transcript = replay(&[AgentEvent::QuestionRequest {
            id: RequestId::new("q-indexed"),
            title: "Pick".into(),
            questions: Vec::new(),
        }]);
        transcript.prepend_items(vec![
            Item::StatusNote("older one".into()),
            Item::StatusNote("older two".into()),
        ]);
        let answers: QuestionAnswers = vec![("Strategy".into(), "Linear".into())].into();
        transcript.answer_question(&RequestId::new("q-indexed"), answers.clone());
        let Some(Item::Question(prompt)) = transcript.items.get(2) else {
            panic!("missing question after prepending");
        };
        assert!(Arc::ptr_eq(prompt.answers.as_ref().unwrap(), &answers));
    }

    #[test]
    fn truncating_a_turn_drops_stale_prompt_positions() {
        let mut transcript = replay(&[
            AgentEvent::UserMessage("first".into()),
            AgentEvent::UserMessage("second".into()),
            AgentEvent::QuestionRequest {
                id: RequestId::new("q-truncated"),
                title: "Pick".into(),
                questions: Vec::new(),
            },
        ]);
        assert!(
            transcript
                .request_positions
                .contains_key(&RequestId::new("q-truncated"))
        );
        transcript.truncate_to_turn(1);
        assert!(
            !transcript
                .request_positions
                .contains_key(&RequestId::new("q-truncated"))
        );
    }

    #[test]
    fn question_resolution_application_shares_the_answer_allocation() {
        let answers: QuestionAnswers = vec![("Strategy".into(), "Linear".into())].into();
        let event = AgentEvent::QuestionResolved {
            id: RequestId::new("q-shared"),
            answers: answers.clone(),
        };
        let mut transcript = replay(&[AgentEvent::QuestionRequest {
            id: RequestId::new("q-shared"),
            title: "Pick".into(),
            questions: vec![AgentQuestion {
                header: "Strategy".into(),
                question: "Which?".into(),
                options: Vec::new(),
                multi_select: false,
            }],
        }]);
        transcript.apply_owned(event);
        let Some(Item::Question(prompt)) = transcript
            .items
            .iter()
            .find(|item| matches!(item, Item::Question(_)))
        else {
            panic!("missing question");
        };
        assert!(Arc::ptr_eq(prompt.answers.as_ref().unwrap(), &answers));
    }

    #[test]
    fn text_deltas_join_into_one_assistant_item() {
        let transcript = replay(&[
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
        let mut transcript = replay(&turn_events("add retry", 1));
        let request = transcript.pending_permission().expect("pending").id.clone();
        transcript.answer_permission(&request, "allow-once");
        assert_eq!(transcript.pending_permission(), None);
    }

    fn permission_request(id: &str, title: &str) -> AgentEvent {
        AgentEvent::PermissionRequest {
            id: RequestId::new(id),
            tool_call: None,
            title: title.into(),
            detail: None,
            options: vec![PermissionOption {
                id: "allow-once".into(),
                label: "Allow once".into(),
                kind: PermissionKind::AllowOnce,
            }],
        }
    }

    #[test]
    fn duplicate_permission_resolution_is_a_noop() {
        let request = RequestId::new("duplicate-permission");
        let mut transcript = replay(&[permission_request("duplicate-permission", "Run?")]);
        transcript.apply(&AgentEvent::PermissionResolved {
            id: request.clone(),
            option: "allow-once".into(),
        });
        let revision = transcript.revision;
        transcript.apply(&AgentEvent::PermissionResolved {
            id: request,
            option: "allow-once".into(),
        });
        assert_eq!(transcript.revision, revision);
    }

    #[test]
    fn a_conflicting_shared_resolution_replaces_the_optimistic_answer() {
        let request = RequestId::new("conflicting-permission");
        let mut transcript = replay(&[permission_request("conflicting-permission", "Run?")]);
        transcript.answer_permission(&request, "reject-once");
        transcript.apply(&AgentEvent::PermissionResolved {
            id: request.clone(),
            option: "allow-once".into(),
        });
        let Some(Item::Permission(prompt)) = transcript.items.last() else {
            panic!("expected permission prompt");
        };
        assert_eq!(prompt.answer.as_deref(), Some("allow-once"));
        let revision = transcript.revision;
        transcript.apply(&AgentEvent::PermissionResolved {
            id: request,
            option: "allow-once".into(),
        });
        assert_eq!(transcript.revision, revision);
    }

    #[test]
    fn an_older_permission_remains_pending_when_the_newer_one_resolves_first() {
        let older = RequestId::new("older-permission");
        let newer = RequestId::new("newer-permission");
        let mut transcript = replay(&[
            permission_request("older-permission", "Older?"),
            permission_request("newer-permission", "Newer?"),
        ]);
        transcript.apply_owned(AgentEvent::PermissionResolved {
            id: newer,
            option: "allow-once".into(),
        });
        assert_eq!(
            transcript.pending_permission().map(|prompt| &prompt.id),
            Some(&older)
        );
        transcript.apply_owned(AgentEvent::PermissionResolved {
            id: older,
            option: "allow-once".into(),
        });
        assert_eq!(transcript.pending_permission(), None);
    }

    #[test]
    fn approval_details_preserve_blank_lines_and_escape_tabs() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::PermissionRequest {
                    id: RequestId::new("multiline-permission"),
                    tool_call: None,
                    title: "Run a multiline command?".into(),
                    detail: Some("printf 'name\tvalue'\n\ncat out.tsv".into()),
                    options: vec![PermissionOption {
                        id: "allow-once".into(),
                        label: "Allow once".into(),
                        kind: PermissionKind::AllowOnce,
                    }],
                },
            }),
        );
        let screen = render(&state);
        let lines: Vec<&str> = screen.lines().collect();
        let command = lines
            .iter()
            .position(|line| line.contains("printf 'name\\tvalue'"))
            .expect("escaped command line");
        let after_blank = lines
            .iter()
            .position(|line| line.contains("cat out.tsv"))
            .expect("line after the blank line");
        assert_eq!(after_blank, command + 2, "{screen}");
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
        assert!(render(&state).contains("cargo test --workspace"));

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
        let mut transcript = replay(&turn_events("add retry", 1));
        transcript.apply(&AgentEvent::TurnEnded(StopReason::Cancelled));
        assert_eq!(transcript.pending_permission(), None);
    }

    #[test]
    fn a_tool_update_changes_the_existing_work_row() {
        let mut events = turn_events("add retry", 1);
        events.extend(after_permission(true, 1));
        let transcript = replay(&events);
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
    fn work_visibility_modes_hide_completed_and_all_tool_rows() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        for (id, title, status) in [
            (
                "done-tool",
                "finished database migration",
                hl_core::ToolStatus::Completed,
            ),
            (
                "failed-tool",
                "failed cache rebuild",
                hl_core::ToolStatus::Failed,
            ),
        ] {
            dispatch(
                &mut state,
                agent(AgentEvent::ToolCall(hl_core::ToolCall {
                    id: hl_core::ToolCallId::new(id),
                    kind: hl_core::ToolKind::Execute,
                    title: title.into(),
                    status,
                    content: Vec::new(),
                })),
            );
            dispatch(
                &mut state,
                agent(AgentEvent::TextDelta("separator\n".into())),
            );
        }
        let cycle = || Action::Command(Command::new("transcript.workVisibility"));
        assert!(render(&state).contains("finished database migration"));
        assert!(render(&state).contains("failed cache rebuild"));
        dispatch(&mut state, cycle());
        let hidden_successful = render(&state);
        assert!(!hidden_successful.contains("finished database migration"));
        assert!(hidden_successful.contains("failed cache rebuild"));
        dispatch(&mut state, cycle());
        let hidden_all = render(&state);
        assert!(!hidden_all.contains("finished database migration"));
        assert!(!hidden_all.contains("failed cache rebuild"));
        assert!(hidden_all.contains("separator"));
        dispatch(&mut state, cycle());
        assert!(render(&state).contains("separator"));
        dispatch(&mut state, cycle());
        assert!(render(&state).contains("finished database migration"));
    }

    #[test]
    fn zen_hides_work_and_intermediate_assistant_replies() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        for event in [
            AgentEvent::UserMessage("finish the migration".into()),
            AgentEvent::TextDelta("I will inspect the schema first.".into()),
            AgentEvent::ToolCall(hl_core::ToolCall {
                id: hl_core::ToolCallId::new("inspect-schema"),
                kind: hl_core::ToolKind::Execute,
                title: "inspect schema".into(),
                status: hl_core::ToolStatus::Completed,
                content: Vec::new(),
            }),
            AgentEvent::TextDelta("The migration is complete.".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        ] {
            dispatch(&mut state, agent(event));
        }
        dispatch(
            &mut state,
            Action::Command(Command::with_arg("transcript.workVisibility", "zen")),
        );
        let rendered = render(&state);
        assert!(rendered.contains("finish the migration"));
        assert!(!rendered.contains("inspect schema"));
        assert!(!rendered.contains("I will inspect the schema first."));
        assert!(rendered.contains("The migration is complete."));
    }

    #[test]
    fn zen_can_reveal_large_intermediate_replies_again() {
        let mut state = booted(120, 40);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        for turn in 0..2 {
            for event in [
                AgentEvent::UserMessage(format!("build {turn}")),
                AgentEvent::TextDelta(format!(
                    "{}\n\nintermediate {turn}",
                    "progress ".repeat(6000)
                )),
                AgentEvent::ToolCall(hl_core::ToolCall {
                    id: hl_core::ToolCallId::new(format!("check-{turn}")),
                    kind: hl_core::ToolKind::Execute,
                    title: "check".into(),
                    status: hl_core::ToolStatus::Completed,
                    content: Vec::new(),
                }),
                AgentEvent::TextDelta(format!("finished {turn}")),
                AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            ] {
                dispatch(
                    &mut state,
                    Action::Engine(EngineEvent::Agent { session, event }),
                );
            }
        }
        for mode in ["zen", "show", "zen"] {
            dispatch(
                &mut state,
                Action::Command(Command::with_arg("transcript.workVisibility", mode)),
            );
            let screen = render(&state);
            assert!(screen.contains("finished 1"));
            assert_eq!(screen.contains("intermediate 1"), mode == "show");
        }
    }

    #[test]
    fn hidden_work_after_a_turn_keeps_incremental_cache_rows() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        for event in [
            AgentEvent::UserMessage("first prompt".into()),
            AgentEvent::TextDelta("first reply".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        ] {
            dispatch(&mut state, agent(event));
        }
        dispatch(
            &mut state,
            Action::Command(Command::with_arg(
                "transcript.workVisibility",
                "hide-successful",
            )),
        );
        assert!(render(&state).contains("first prompt"));
        dispatch(
            &mut state,
            agent(AgentEvent::ShellOutput {
                command: "true".into(),
                output: String::new(),
                exit_code: Some(0),
                local_only: true,
                verification: false,
            }),
        );
        let _ = render(&state);
        dispatch(
            &mut state,
            agent(AgentEvent::UserMessage("next prompt".into())),
        );
        let rendered = render(&state);
        assert!(rendered.contains("first prompt"));
        assert!(rendered.contains("first reply"));
        assert!(rendered.contains("next prompt"));
    }

    #[test]
    fn work_visibility_arguments_are_case_insensitive_and_invalid_values_warn() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+1");
        dispatch(
            &mut state,
            Action::Command(Command::with_arg("transcript.workVisibility", "ZEN")),
        );
        assert!(render(&state).contains("zen: hiding tool calls"));
        dispatch(
            &mut state,
            Action::Command(Command::with_arg("transcript.workVisibility", "oops")),
        );
        let rendered = render(&state);
        assert!(rendered.contains("Unknown work visibility"));
        assert!(!rendered.contains("showing all tool calls"));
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
    fn open_at_last_message_places_the_last_prompt_at_the_top() {
        let mut state = booted(72, 12);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        for index in 0..8 {
            dispatch(
                &mut state,
                agent(AgentEvent::UserMessage(format!("prompt {index}"))),
            );
            dispatch(
                &mut state,
                agent(AgentEvent::TextDelta(format!("reply {index}\n"))),
            );
        }
        dispatch(
            &mut state,
            agent(AgentEvent::UserMessage("final prompt".into())),
        );
        dispatch(
            &mut state,
            agent(AgentEvent::TextDelta(
                (0..30)
                    .map(|line| format!("final reply line {line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
        );

        dispatch(
            &mut state,
            Action::Composer(crate::composer::Msg::SetText(
                "draft line 1\ndraft line 2\ndraft line 3\ndraft line 4".into(),
            )),
        );
        press(&mut state, "alt+2");
        press(&mut state, "alt+1");
        assert!(!render(&state).contains("final prompt"));

        dispatch(
            &mut state,
            Action::Command(Command::new("transcript.openAtLastMessage")),
        );
        press(&mut state, "alt+2");
        press(&mut state, "alt+1");
        let screen = render(&state);
        assert!(screen.contains("final prompt"), "{screen}");
        assert!(!screen.contains("final reply line 29"), "{screen}");
    }

    fn forward_sync_open_state() -> (crate::app::AppState, hl_core::SessionId) {
        let mut state = booted(72, 12);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("first cached prompt".into()),
                    AgentEvent::TextDelta(
                        (0..24)
                            .map(|line| format!("first cached reply line {line}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                    AgentEvent::UserMessage("cached older prompt".into()),
                    AgentEvent::TextDelta(
                        (0..24)
                            .map(|line| format!("cached reply line {line}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                ],
                complete: false,
                base_seq: 0,
                next_seq: 1,
                cursor_hash: 11,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
        dispatch(
            &mut state,
            Action::Command(Command::new("transcript.openAtLastMessage")),
        );
        press(&mut state, "alt+2");
        press(&mut state, "alt+1");
        assert!(render(&state).contains("cached older prompt"));
        assert!(state.transcript.open_at_last_pending);
        (state, session)
    }

    fn deliver_forward_sync(state: &mut crate::app::AppState, session: hl_core::SessionId) {
        dispatch(
            state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("forward synced prompt".into()),
                    AgentEvent::TextDelta(
                        (0..24)
                            .map(|line| format!("synced reply line {line}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                ],
                complete: false,
                base_seq: 1,
                next_seq: 2,
                cursor_hash: 12,
                reset: false,
                speculative_tail: false,
                has_more: false,
            }),
        );
    }

    #[test]
    fn open_at_last_message_repositions_when_forward_sync_adds_a_prompt() {
        let (mut state, session) = forward_sync_open_state();
        deliver_forward_sync(&mut state, session);
        let screen = render(&state);
        assert!(screen.contains("forward synced prompt"), "{screen}");
    }

    #[test]
    fn open_at_last_message_follows_a_short_reply_as_it_streams() {
        let mut state = booted(72, 12);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        let agent = |event| Action::Engine(EngineEvent::Agent { session, event });
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![
                    AgentEvent::UserMessage("earlier prompt".into()),
                    AgentEvent::TextDelta(
                        (0..30)
                            .map(|line| format!("earlier reply line {line}"))
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                    AgentEvent::UserMessage("streaming prompt".into()),
                    AgentEvent::TextDelta("short initial reply".into()),
                    AgentEvent::TurnEnded(StopReason::EndTurn),
                ],
                complete: true,
                base_seq: 0,
                next_seq: 1,
                cursor_hash: 11,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
        dispatch(
            &mut state,
            Action::Command(Command::new("transcript.openAtLastMessage")),
        );
        press(&mut state, "alt+2");
        press(&mut state, "alt+1");
        assert!(render(&state).contains("streaming prompt"));
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: Vec::new(),
                complete: true,
                base_seq: 1,
                next_seq: 1,
                cursor_hash: 11,
                reset: false,
                speculative_tail: false,
                has_more: false,
            }),
        );

        dispatch(
            &mut state,
            agent(AgentEvent::TextDelta(format!(
                "\n{}",
                (0..12)
                    .map(|line| format!("streamed continuation line {line}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ))),
        );
        let screen = render(&state);
        assert!(screen.contains("streamed continuation line 3"), "{screen}");
    }

    #[test]
    fn open_at_last_message_waits_for_forward_synced_prompts() {
        let (mut state, session) = forward_sync_open_state();
        press(&mut state, "ctrl+up");
        assert!(render(&state).contains("first cached prompt"));

        deliver_forward_sync(&mut state, session);
        let screen = render(&state);
        assert!(screen.contains("first cached prompt"), "{screen}");
        assert!(!screen.contains("forward synced prompt"), "{screen}");
    }

    #[test]
    fn open_at_last_message_does_not_override_transcript_search() {
        let (mut state, session) = forward_sync_open_state();
        dispatch(
            &mut state,
            Action::Command(Command::with_arg("transcript.search", "first cached")),
        );
        press(&mut state, "enter");
        assert!(render(&state).contains("first cached prompt"));
        assert!(!state.transcript.open_at_last_pending);

        deliver_forward_sync(&mut state, session);
        let screen = render(&state);
        assert!(screen.contains("first cached prompt"), "{screen}");
        assert!(!screen.contains("forward synced prompt"), "{screen}");
    }

    #[test]
    fn open_at_last_message_other_navigation_cancels_pending_positioning() {
        for command in [
            "transcript.search",
            "transcript.clearView",
            "transcript.toggle",
            "transcript.nextRow",
            "transcript.prevRow",
        ] {
            let (mut state, _) = forward_sync_open_state();
            dispatch(&mut state, Action::Command(Command::new(command)));
            assert!(
                !state.transcript.open_at_last_pending,
                "{command} did not cancel pending positioning"
            );
        }
    }

    #[test]
    fn open_at_last_message_loads_earlier_history_when_the_tail_has_no_prompt() {
        let mut state = booted(72, 12);
        press(&mut state, "alt+1");
        let session = state.model.active.unwrap();
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::SessionCleared { session }),
        );
        dispatch(
            &mut state,
            Action::Engine(EngineEvent::History {
                session,
                events: vec![AgentEvent::TextDelta(
                    "tail output without its prompt".into(),
                )],
                complete: false,
                base_seq: 300,
                next_seq: 301,
                cursor_hash: 21,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );

        let effects = dispatch(
            &mut state,
            Action::Command(Command::new("transcript.openAtLastMessage")),
        );
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                crate::app::Effect::Engine(hl_core::EngineCommand::SyncBefore {
                    session: effect_session,
                    before_seq: 300,
                    ..
                }) if *effect_session == session
            )),
            "{effects:?} session={session:?} base={:?} cursor={:?} transcript={}",
            state.model.history_base_seq(session),
            state.model.history_cursor(session),
            state.model.transcripts.contains_key(&session)
        );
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
    fn case_insensitive_search_matches_ascii_without_lowercase_allocation() {
        assert!(contains_case_insensitive(
            "Ordinary Needle answer",
            "needle"
        ));
        assert!(contains_case_insensitive("needle answer", "NEEDLE"));
        assert!(!contains_case_insensitive("ordinary answer", "needle"));
    }

    #[test]
    fn case_insensitive_search_preserves_unicode_fallback() {
        assert!(contains_case_insensitive(
            "RÉSUMÉ details",
            &fold_search_text("sumé")
        ));
        assert!(contains_case_insensitive("RÉSUMÉ details", "sumé"));
        assert!(contains_case_insensitive("RÉSUMÉ details", "resume"));
        assert!(contains_case_insensitive("Straße details", "strasse"));
        assert!(contains_case_insensitive("Cre\u{0301}er details", "creer"));
        assert!(contains_case_insensitive("Ada’s details", "ada's"));
        assert!(contains_case_insensitive("Ada’s “Mac”", "ada's \"mac\""));
        assert!(contains_case_insensitive("l’atelier", "l'atelier"));
    }

    #[test]
    fn transcript_search_refreshes_after_new_content_arrives() {
        let mut state = booted(120, 40);
        let session = state.model.active.unwrap();
        let event = |event| Action::Engine(EngineEvent::Agent { session, event });
        dispatch(
            &mut state,
            event(AgentEvent::UserMessage("cachemarker first".into())),
        );
        press(&mut state, "ctrl+f");
        type_text(&mut state, "cachemarker");
        assert!(render(&state).contains("(1/1)"));
        type_text(&mut state, "x");
        assert!(render(&state).contains("0 matches"));
        press(&mut state, "backspace");
        assert!(render(&state).contains("(1/1)"));

        dispatch(
            &mut state,
            event(AgentEvent::UserMessage("cachemarker second".into())),
        );
        assert!(render(&state).contains("(1/2)"));
    }

    #[test]
    fn verification_failures_round_trip_and_are_repairable() {
        let mut transcript = Transcript::default();
        transcript.apply(&AgentEvent::ShellOutput {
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
        transcript.apply(&AgentEvent::ShellOutput {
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
        transcript.apply(&AgentEvent::ShellOutput {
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
    fn slash_copy_last_copies_exactly_while_slash_copy_opens_the_picker() {
        let mut state = booted(120, 40);
        press(&mut state, "alt+4");
        let expected = state
            .model
            .active_transcript()
            .and_then(Transcript::last_assistant_message)
            .unwrap()
            .to_owned();

        crate::testing::type_text(&mut state, "/copy-last");
        let effects = press(&mut state, "enter");
        let copies: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::CopyText(text) => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(copies, vec![&expected]);
        assert!(!crate::picker::captures_input(&state.picker));

        crate::testing::type_text(&mut state, "/copy");
        let effects = press(&mut state, "enter");
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::CopyText(_)))
        );
        assert!(crate::picker::captures_input(&state.picker));
        let screen = render(&state);
        assert!(screen.contains("Copy from transcript"));
        assert!(screen.contains("Code block 1 (rust)"));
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
        transcript.apply(&AgentEvent::ReviewResult(ReviewResult {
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
}

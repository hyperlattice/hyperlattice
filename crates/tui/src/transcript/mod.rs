mod render;

use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::keymap::Keymap;
use crate::model::Model;
use crate::prefs::Prefs;
use crate::theme::{Role, Theme};
use crate::{paths, ui};
use hl_core::{
    AgentEvent, AgentQuestion, FileDiff, Notice, NoticeLevel, PermissionOption, PlanDecision,
    PlanItem, PlanProposal, ProviderError, RequestId, StopReason, SubagentInfo, ToolCall,
    ToolCallId, ToolContent,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use std::collections::HashSet;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Transcript {
    pub items: Vec<Item>,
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
    Compacted {
        summary: String,
        before_tokens: Option<u64>,
        after_tokens: Option<u64>,
    },
    Shell {
        command: String,
        output: String,
        exit_code: Option<i32>,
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

impl Transcript {
    pub fn apply(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::UserMessage(text) => self.push_user(text),
            AgentEvent::TextDelta(text) => match self.items.last_mut() {
                Some(Item::Assistant(existing)) => existing.push_str(text),
                _ => self.items.push(Item::Assistant(text.clone())),
            },
            AgentEvent::ThoughtDelta(text) => match self.items.last_mut() {
                Some(Item::Thought(existing)) => existing.push_str(text),
                _ => self.items.push(Item::Thought(text.clone())),
            },
            AgentEvent::ToolCall(call) => match self.tool_mut(&call.id) {
                Some(existing) => *existing = call.clone(),
                None => self.items.push(Item::Tool(call.clone())),
            },
            AgentEvent::ToolUpdate(update) => {
                if let Some(call) = self.tool_mut(&update.id) {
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
                options,
            } => self.items.push(Item::Permission(PermissionPrompt {
                id: id.clone(),
                tool_call: tool_call.clone(),
                title: title.clone(),
                options: options.clone(),
                answer: None,
            })),
            AgentEvent::QuestionRequest {
                id,
                title,
                questions,
            } => self.items.push(Item::Question(QuestionPrompt {
                id: id.clone(),
                title: title.clone(),
                questions: questions.clone(),
                answers: None,
            })),
            AgentEvent::SubagentUpdate(info) => match self.subagent_mut(&info.id) {
                Some(existing) => *existing = info.clone(),
                None => self.items.push(Item::Subagent(info.clone())),
            },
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
            } => self.items.push(Item::Shell {
                command: command.clone(),
                output: output.clone(),
                exit_code: *exit_code,
            }),
            AgentEvent::StatusNote(note) => self.items.push(Item::StatusNote(note.clone())),
            AgentEvent::TurnEnded(reason) => self.items.push(Item::TurnEnd(*reason)),
            AgentEvent::Error(error) => self.items.push(Item::Error(error.clone())),
        }
    }

    pub fn push_user(&mut self, text: &str) {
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
    }

    pub fn last_assistant_message(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|item| match item {
            Item::Assistant(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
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
        for item in &mut self.items {
            if let Item::PlanProposal(proposal) = item
                && proposal.proposal.id == *request
            {
                proposal.decision = Some(decision.clone());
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
}

impl Fold {
    fn encode(self) -> String {
        match self {
            Self::Group(index) => format!("group:{index}"),
            Self::Item(index) => format!("item:{index}"),
        }
    }

    fn parse(text: &str) -> Option<Self> {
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

#[derive(Clone, Debug)]
pub struct State {
    top: Option<usize>,
    expanded: HashSet<Fold>,
    selected: Option<Fold>,
    verbose: bool,
    show_thinking: bool,
    search: Option<SearchState>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            top: None,
            expanded: HashSet::new(),
            selected: None,
            verbose: false,
            show_thinking: true,
            search: None,
        }
    }
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.verbose = prefs.verbose_transcript;
    state.show_thinking = prefs.show_thinking;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.verbose_transcript = state.verbose;
    prefs.show_thinking = state.show_thinking;
}

pub fn captures_input(state: &State) -> bool {
    state.search.as_ref().is_some_and(|search| search.editing)
}

pub fn is_verbose(state: &State) -> bool {
    state.verbose
}

pub fn shows_thinking(state: &State) -> bool {
    state.show_thinking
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
        ("transcript.scrollToTop", "Transcript: scroll to the top"),
        (
            "transcript.scrollToBottom",
            "Transcript: scroll to the bottom",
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

fn banner(model: &Model, keymap: &Keymap) -> render::Banner {
    let key =
        |id: &str, fallback: &str| ui::key_label(keymap, id).unwrap_or_else(|| fallback.into());
    let session = model.active_session();
    let transcript = model.active_transcript();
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
            facts.push(("account", format!("{name}{identity}")));
            facts.push(("directory", paths::display(&session.cwd)));
            let hands_off = model.hands_off(session.id);
            if hands_off {
                facts.push((
                    "continue",
                    "Enter opens this chat in the account's own CLI".into(),
                ));
            }
            if empty {
                tips.push(if hands_off {
                    format!("Type a message and press Enter. {name} runs full screen, then you come back here")
                } else {
                    "Type a message and press Enter to send it".into()
                });
                tips.push("/ commands  ·  @ mention a file  ·  ? shortcuts".into());
                tips.push(format!(
                    "{} new chat  ·  {} search everything  ·  {} show or hide chats",
                    key("session.new", "Ctrl+N"),
                    key("palette.open", "Ctrl+P"),
                    key("sidebar.toggle", "Ctrl+B"),
                ));
            }
        }
        None => {
            if let Some(project) = model.workspace.and_then(|id| model.project(id)) {
                facts.push(("directory", paths::display(&project.root)));
            }
            tips.push(format!(
                "Pick a chat on the left, or press {} to start one",
                key("session.new", "Ctrl+N")
            ));
            tips.push("? shows every shortcut".into());
        }
    }
    render::Banner { facts, tips }
}

fn all_rows(
    state: &State,
    model: &Model,
    keymap: &Keymap,
    theme: &Theme,
    width: u16,
) -> Vec<render::Row> {
    let mut rows = render::banner(&banner(model, keymap), theme, width);
    if let Some(transcript) = model.active_transcript() {
        rows.extend(render::rows(state, transcript, theme, width));
    }
    rows
}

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

fn work_rows(rows: &[render::Row]) -> Vec<(usize, Fold)> {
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

fn search_matches(rows: &[render::Row], query: &str) -> Vec<usize> {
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

fn jump_to_match(state: &mut State, rows: &[render::Row], height: u16) {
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
            state.search = None;
        }
        Msg::Follow => {
            state.top = None;
            state.selected = None;
        }
        Msg::Key(key) => {
            if let Some(search) = &mut state.search
                && search.editing
            {
                let area = body(cx.layout.transcript, cx.focus);
                match key.code {
                    KeyCode::Esc => {
                        state.search = None;
                    }
                    KeyCode::Enter => {
                        search.editing = false;
                        let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Backspace => {
                        search.query.pop();
                        search.current = 0;
                        let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    KeyCode::Char(c)
                        if !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        search.query.push(c);
                        search.current = 0;
                        let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
                        jump_to_match(state, &rows, area.height);
                    }
                    _ => {}
                }
                return Vec::new();
            }
            if state.search.is_some() {
                let area = body(cx.layout.transcript, cx.focus);
                let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
                match key.code {
                    KeyCode::Char('n') => {
                        if let Some(search) = &mut state.search {
                            search.current = search.current.saturating_add(1);
                        }
                        jump_to_match(state, &rows, area.height);
                        return Vec::new();
                    }
                    KeyCode::Char('N') => {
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
                    KeyCode::Esc => {
                        state.search = None;
                        return Vec::new();
                    }
                    _ => {}
                }
            }
            return match key.code {
                KeyCode::Up | KeyCode::PageUp => command("transcript.scrollUp"),
                KeyCode::Down | KeyCode::PageDown => command("transcript.scrollDown"),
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
                let area = body(cx.layout.transcript, cx.focus);
                if crate::ui::contains(area, mouse.column, mouse.row) {
                    let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
                    let first = top(state, rows.len(), area.height);
                    let index = first + usize::from(mouse.row - area.y);
                    if let Some(fold) = rows.get(index).and_then(|row| row.fold) {
                        return vec![Action::Command(Command::with_arg(
                            "transcript.toggle",
                            fold.encode(),
                        ))];
                    }
                }
            }
            _ => {}
        },
        Msg::Command(command) => {
            if command.id == "transcript.scrollToBottom" {
                state.top = None;
                state.selected = None;
                return Vec::new();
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
            if command.id == "transcript.copyLast" {
                let Some(text) = cx
                    .model
                    .active_transcript()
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
            let area = body(cx.layout.transcript, cx.focus);
            let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
            let first = top(state, rows.len(), area.height);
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
                "transcript.scrollToTop" => {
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
                        state.top = Some(first);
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

fn body(area: Rect, focus: Focus) -> Rect {
    if focus == Focus::Transcript && area.width > 2 {
        Rect::new(area.x + 1, area.y, area.width - 1, area.height)
    } else {
        area
    }
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let inner = body(area, cx.focus);
    if inner != area {
        for y in area.y..area.bottom() {
            buf.set_stringn(area.x, y, "▎", 1, cx.theme.fg(Role::BorderFocus));
        }
    }
    let mut area = inner;
    let rows = all_rows(state, cx.model, cx.keymap, cx.theme, area.width);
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
                " Find: {}_   ({count})   Enter confirm · Esc close",
                search.query
            )
        } else {
            format!(
                " Find: {}   ({count})   n/N next/prev · Esc close",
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
    let active_match = state
        .search
        .as_ref()
        .and_then(|s| matches.get(s.current).copied());
    for (offset, (y, row)) in (area.y..area.bottom())
        .zip(rows.into_iter().skip(first))
        .enumerate()
    {
        let row_index = first + offset;
        let highlighted = active_match == Some(row_index)
            || (cx.focus == Focus::Transcript && row.fold.is_some() && row.fold == state.selected);
        if highlighted {
            buf.set_style(
                Rect::new(area.x, y, area.width, 1),
                cx.theme.bg(Role::SelectionBg),
            );
        }
        buf.set_line(area.x, y, &row.line, area.width);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::update as dispatch;
    use crate::testing::{booted, press, render};
    use hl_core::EngineEvent;
    use hl_engine::fake::{after_permission, turn_events};
    use std::path::PathBuf;

    fn replay(events: &[AgentEvent]) -> Transcript {
        let mut transcript = Transcript::default();
        for event in events {
            transcript.apply(event);
        }
        transcript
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
        assert!(screen.contains("2 work rows") && !screen.contains("new line"));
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

        crate::testing::type_text(&mut state, "/copy");
        let effects = press(&mut state, "enter");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CopyText(t) if t.contains("retries with backoff")))
        );
    }
}

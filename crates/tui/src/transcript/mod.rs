mod render;

use crate::app::{Action, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::theme::Role;
use hl_core::{
    AgentEvent, FileDiff, PermissionOption, PlanItem, ProviderError, RequestId, StopReason,
    ToolCall, ToolCallId,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::widgets::{Paragraph, Widget};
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
    Permission(PermissionPrompt),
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
            AgentEvent::TurnEnded(reason) => self.items.push(Item::TurnEnd(*reason)),
            AgentEvent::Error(error) => self.items.push(Item::Error(error.clone())),
        }
    }

    pub fn push_user(&mut self, text: &str) {
        self.items.push(Item::User(text.to_owned()));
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

    fn tool_mut(&mut self, id: &ToolCallId) -> Option<&mut ToolCall> {
        self.items.iter_mut().rev().find_map(|item| match item {
            Item::Tool(call) if call.id == *id => Some(call),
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

#[derive(Clone, Debug, Default)]
pub struct State {
    top: Option<usize>,
    expanded: HashSet<Fold>,
    selected: Option<Fold>,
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

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::SessionChanged => *state = State::default(),
        Msg::Follow => {
            state.top = None;
            state.selected = None;
        }
        Msg::Key(key) => {
            return match key.code {
                KeyCode::Up | KeyCode::PageUp => command("transcript.scrollUp"),
                KeyCode::Down | KeyCode::PageDown => command("transcript.scrollDown"),
                KeyCode::Home => command("transcript.scrollToTop"),
                KeyCode::End => command("transcript.scrollToBottom"),
                KeyCode::Tab => command("transcript.nextRow"),
                KeyCode::BackTab => command("transcript.prevRow"),
                KeyCode::Enter | KeyCode::Char(' ') => command("transcript.toggle"),
                _ => Vec::new(),
            };
        }
        Msg::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => return command("transcript.scrollUp"),
            MouseEventKind::ScrollDown => return command("transcript.scrollDown"),
            MouseEventKind::Down(MouseButton::Left) => {
                let area = cx.layout.transcript;
                if let Some(transcript) = cx.model.active_transcript()
                    && crate::ui::contains(area, mouse.column, mouse.row)
                {
                    let rows = render::rows(state, transcript, cx.theme, area.width);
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
            let Some(transcript) = cx.model.active_transcript() else {
                return Vec::new();
            };
            let area = cx.layout.transcript;
            let rows = render::rows(state, transcript, cx.theme, area.width);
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

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(transcript) = cx.model.active_transcript() else {
        Paragraph::new("No session selected")
            .style(cx.theme.fg(Role::TextMuted))
            .render(area, buf);
        return;
    };
    let rows = render::rows(state, transcript, cx.theme, area.width);
    let first = top(state, rows.len(), area.height);
    for (y, row) in (area.y..area.bottom()).zip(rows.into_iter().skip(first)) {
        if cx.focus == Focus::Transcript && row.fold.is_some() && row.fold == state.selected {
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
        press(&mut state, "alt+6");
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
        press(&mut state, "alt+6");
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
        assert!(render(&state).contains("Line 00"));
        dispatch(&mut state, append("Latest streamed line".into()));
        assert!(render(&state).contains("Line 00"));
        assert!(!render(&state).contains("Latest streamed line"));
        press(&mut state, "end");
        assert!(render(&state).contains("Latest streamed line"));
    }
}

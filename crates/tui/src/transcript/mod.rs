use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::theme::Role;
use hl_core::{
    AgentEvent, FileDiff, PermissionOption, PlanItem, ProviderError, RequestId, StopReason,
    ToolCall, ToolCallId,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget};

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

#[derive(Clone, Debug, Default)]
pub struct State {
    scroll_up: u16,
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
    vec![
        CommandSpec::new("transcript.scrollUp", "Transcript: scroll up"),
        CommandSpec::new("transcript.scrollDown", "Transcript: scroll down"),
        CommandSpec::new(
            "transcript.scrollToBottom",
            "Transcript: scroll to the bottom",
        ),
    ]
}

pub fn update(state: &mut State, msg: Msg, _cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "transcript.scrollUp" => state.scroll_up = state.scroll_up.saturating_add(5),
            "transcript.scrollDown" => state.scroll_up = state.scroll_up.saturating_sub(5),
            "transcript.scrollToBottom" => state.scroll_up = 0,
            _ => {}
        },
        Msg::SessionChanged | Msg::Follow => state.scroll_up = 0,
        Msg::Key(_) | Msg::Mouse(_) => {}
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
    let mut lines: Vec<Line> = Vec::new();
    for item in &transcript.items {
        let (role, text) = match item {
            Item::User(text) => (Role::MessageUser, format!("you  {text}")),
            Item::Assistant(text) => (Role::MessageAssistant, text.clone()),
            Item::Thought(text) => (Role::MessageThought, format!("thinking  {text}")),
            Item::Tool(call) => (
                Role::WorkSummary,
                format!("  > {} [{:?}]", call.title, call.status),
            ),
            Item::Diff(diff) => (
                Role::WorkSummary,
                format!("  > diff {}", diff.path.display()),
            ),
            Item::Plan(plan) => (
                Role::WorkSummary,
                format!("  > plan with {} steps", plan.len()),
            ),
            Item::Permission(prompt) => (
                Role::StatusWaiting,
                match &prompt.answer {
                    Some(answer) => format!("  ? {}  {answer}", prompt.title),
                    None => format!("  ? {}  [y] once [a] always [n] reject", prompt.title),
                },
            ),
            Item::Error(error) => (Role::Error, format!("error  {}", error.message)),
            Item::TurnEnd(_) => continue,
        };
        let style = cx.theme.fg(role);
        for line in text.lines() {
            let chars: Vec<char> = line.chars().collect();
            if chars.is_empty() {
                lines.push(Line::default());
            }
            for chunk in chars.chunks(usize::from(area.width.max(1))) {
                lines.push(Line::styled(chunk.iter().collect::<String>(), style));
            }
        }
        lines.push(Line::default());
    }
    let end = lines
        .len()
        .saturating_sub(usize::from(state.scroll_up))
        .max(usize::from(area.height).min(lines.len()));
    let start = end.saturating_sub(usize::from(area.height));
    Paragraph::new(lines[start..end].to_vec()).render(area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_engine::fake::{after_permission, turn_events};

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
}

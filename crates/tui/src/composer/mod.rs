use crate::app::{Action, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::theme::Role;
use hl_core::{Attachment, SessionId};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders, Widget};
use std::collections::{HashMap, VecDeque};

#[derive(Clone, Debug, Default)]
pub struct State {
    input: String,
    queues: HashMap<SessionId, VecDeque<String>>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    TurnEnded(SessionId),
    Attach(Attachment),
    Picked { tag: String, value: String },
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new(
        "composer.clear",
        "Composer: clear the input",
    )]
}

pub fn captures_input(_state: &State) -> bool {
    false
}

pub fn is_empty(state: &State) -> bool {
    state.input.is_empty()
}

pub fn height(state: &State) -> u16 {
    u16::try_from(state.input.split('\n').count()).unwrap_or(u16::MAX)
}

pub fn queued(state: &State, session: SessionId) -> usize {
    state.queues.get(&session).map_or(0, VecDeque::len)
}

fn submit(session: SessionId, text: String) -> Action {
    Action::SubmitPrompt {
        session,
        text,
        attachments: Vec::new(),
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) if command.id == "composer.clear" => state.input.clear(),
        Msg::Command(_) | Msg::Mouse(_) | Msg::Attach(_) | Msg::Picked { .. } => {}
        Msg::Paste(text) => state
            .input
            .push_str(&text.replace("\r\n", "\n").replace('\r', "\n")),
        Msg::TurnEnded(session) => {
            return state
                .queues
                .get_mut(&session)
                .and_then(VecDeque::pop_front)
                .map(|text| submit(session, text))
                .into_iter()
                .collect();
        }
        Msg::Key(key) => match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => state.input.push('\n'),
            KeyCode::Enter => {
                let Some(session) = cx.model.active else {
                    return Vec::new();
                };
                let text = std::mem::take(&mut state.input).trim().to_owned();
                if text.is_empty() {
                    return Vec::new();
                }
                if cx.model.turn_running(session) {
                    state.queues.entry(session).or_default().push_back(text);
                } else {
                    return vec![submit(session, text)];
                }
            }
            KeyCode::Backspace => {
                state.input.pop();
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                state.input.push(c);
            }
            _ => {}
        },
    }
    Vec::new()
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Composer;
    let block = Block::new()
        .borders(Borders::TOP)
        .border_style(cx.theme.fg(if focused {
            Role::BorderFocus
        } else {
            Role::Border
        }))
        .style(cx.theme.pair(Role::Text, Role::ComposerBg));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.is_empty() {
        return;
    }
    if state.input.is_empty() {
        buf.set_stringn(
            inner.x,
            inner.y,
            "> Send a message",
            inner.width as usize,
            cx.theme.fg(Role::ComposerPlaceholder),
        );
        return;
    }
    let lines: Vec<&str> = state.input.split('\n').collect();
    let skip = lines.len().saturating_sub(inner.height as usize);
    for (index, (y, line)) in (inner.y..inner.bottom()).zip(&lines[skip..]).enumerate() {
        let prefix = if index + skip == 0 { "> " } else { "  " };
        let cursor = if focused && index + skip + 1 == lines.len() {
            "_"
        } else {
            ""
        };
        buf.set_stringn(
            inner.x,
            y,
            format!("{prefix}{line}{cursor}"),
            inner.width as usize,
            cx.theme.fg(Role::Text),
        );
    }
}

pub fn view_footer(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    buf.set_style(area, cx.theme.pair(Role::FooterText, Role::ComposerBg));
    let Some(session) = cx.model.active_session() else {
        return;
    };
    let config = cx
        .model
        .configs
        .get(&session.id)
        .cloned()
        .unwrap_or_default();
    let labels = cx.layout.footer_labels;
    let mut parts = Vec::new();
    if let Some(account) = cx.model.account(session.account) {
        parts.push(format!(
            "{}/{}",
            account.provider.name().to_lowercase(),
            account.label
        ));
    }
    parts.extend(config.model.filter(|_| labels.model));
    parts.extend(config.effort.filter(|_| labels.reasoning));
    parts.extend(config.mode.filter(|_| labels.mode));
    parts.extend(config.permission);
    let waiting = queued(state, session.id);
    if waiting > 0 {
        parts.push(format!("{waiting} queued"));
    }
    buf.set_stringn(
        area.x + 1,
        area.y,
        parts.join(" · "),
        area.width.saturating_sub(1) as usize,
        cx.theme.fg(Role::FooterText),
    );
}

pub fn view_overlay(_state: &State, _cx: &ViewCx, _area: Rect, _buf: &mut Buffer) {}

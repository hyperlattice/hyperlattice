use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::theme::Role;
use chrono::{DateTime, Duration, Utc};
use hl_core::{Notice, NoticeLevel};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::MouseEvent;
use ratatui::layout::Rect;
use std::collections::VecDeque;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Default)]
pub struct State {
    entries: VecDeque<Entry>,
}

#[derive(Clone, Debug)]
struct Entry {
    notice: Notice,
    expires: DateTime<Utc>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Push(Notice),
    Tick,
    Command(Command),
    Mouse(MouseEvent),
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new("notices.dismiss", "Notices: dismiss")]
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Push(notice) => {
            let seconds = match notice.level {
                NoticeLevel::Error | NoticeLevel::Warning => 10,
                NoticeLevel::Info | NoticeLevel::Success => 5,
            };
            state.entries.push_back(Entry {
                notice,
                expires: cx.model.now + Duration::seconds(seconds),
            });
        }
        Msg::Tick => state.entries.retain(|entry| entry.expires > cx.model.now),
        Msg::Command(command) if command.id == "notices.dismiss" => {
            state.entries.pop_front();
        }
        Msg::Command(_) | Msg::Mouse(_) => {}
    }
    Vec::new()
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    for (row, entry) in (area.y..area.bottom()).zip(state.entries.iter().rev().take(3)) {
        let role = match entry.notice.level {
            NoticeLevel::Info => Role::Info,
            NoticeLevel::Success => Role::Success,
            NoticeLevel::Warning => Role::Warning,
            NoticeLevel::Error => Role::Error,
        };
        let text = format!(" {} ", entry.notice.text);
        let width = u16::try_from(text.width())
            .unwrap_or(u16::MAX)
            .min(area.width);
        buf.set_stringn(
            area.right() - width,
            row,
            text,
            width as usize,
            cx.theme.pair(role, Role::OverlayBg),
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{Action, update};
    use crate::testing::{empty, now, render};
    use chrono::Duration;
    use hl_core::{Notice, NoticeLevel};

    #[test]
    fn a_success_notice_expires() {
        let mut state = empty(80, 10);
        update(
            &mut state,
            Action::Notify(Notice {
                level: NoticeLevel::Success,
                text: "Background turn finished".into(),
            }),
        );
        assert!(render(&state).contains("Background turn finished"));
        update(&mut state, Action::Tick(now() + Duration::seconds(5)));
        assert!(!render(&state).contains("Background turn finished"));
    }
}

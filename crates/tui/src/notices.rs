use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::picker::{Item, Kind, Purpose, Spec};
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
    warnings: Vec<(DateTime<Utc>, Notice)>,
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
    DismissUndoable,
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("notices.dismiss", "Notices: dismiss the oldest notice"),
        CommandSpec::new(
            "notices.warnings",
            "Notices: show recent warnings and errors",
        ),
    ]
}

pub fn has_visible(state: &State) -> bool {
    !state.entries.is_empty()
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Push(notice) => {
            if matches!(notice.level, NoticeLevel::Warning | NoticeLevel::Error) {
                state.warnings.push((cx.model.now, notice.clone()));
                if state.warnings.len() > 50 {
                    state.warnings.remove(0);
                }
            }
            let seconds = match notice.level {
                NoticeLevel::Error | NoticeLevel::Warning => 10,
                NoticeLevel::Info | NoticeLevel::Hint | NoticeLevel::Success => 5,
            };
            state.entries.push_back(Entry {
                notice,
                expires: cx.model.now + Duration::seconds(seconds),
            });
        }
        Msg::Tick => state.entries.retain(|entry| entry.expires > cx.model.now),
        Msg::DismissUndoable => {
            if state
                .entries
                .back()
                .is_some_and(|entry| entry.notice.text.contains("undoes this"))
            {
                state.entries.pop_back();
            }
        }
        Msg::Command(command) if command.id == "notices.dismiss" => {
            state.entries.pop_front();
        }
        Msg::Command(command) if command.id == "notices.warnings" => {
            if state.warnings.is_empty() {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "No warnings or errors recorded in this session.".into(),
                })];
            }
            let items = state
                .warnings
                .iter()
                .rev()
                .map(|(at, notice)| {
                    let kind = match notice.level {
                        NoticeLevel::Error => "error",
                        NoticeLevel::Warning => "warning",
                        _ => "info",
                    };
                    Item::new(notice.text.clone(), &notice.text)
                        .detail(format!("{kind} · {}", at.format("%H:%M:%S")))
                })
                .collect();
            return vec![Action::OpenPicker(Spec {
                title: "Recent warnings and errors (Enter copies)".into(),
                kind: Kind::List(items),
                purpose: Purpose::CopyChoice,
            })];
        }
        Msg::Command(_) | Msg::Mouse(_) => {}
    }
    Vec::new()
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    for (row, entry) in (area.y..area.bottom()).zip(state.entries.iter().rev().take(3)) {
        let role = match entry.notice.level {
            NoticeLevel::Info => Role::Info,
            NoticeLevel::Hint => Role::TextMuted,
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
    use crate::commands::Command;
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

    #[test]
    fn recent_warnings_open_from_one_clearly_named_command() {
        let mut state = empty(100, 20);
        update(
            &mut state,
            Action::Command(Command::new("notices.warnings")),
        );
        assert!(render(&state).contains("No warnings or errors recorded"));
        update(
            &mut state,
            Action::Notify(Notice {
                level: NoticeLevel::Error,
                text: "Agent exited".into(),
            }),
        );
        update(
            &mut state,
            Action::Command(Command::new("notices.warnings")),
        );
        let screen = render(&state);
        assert!(screen.contains("Recent warnings and errors"), "{screen}");
        assert!(screen.contains("Agent exited"));
    }
}

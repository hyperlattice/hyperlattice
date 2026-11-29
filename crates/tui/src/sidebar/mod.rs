use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::model::{Model, StatusMark};
use crate::prefs::Prefs;
use crate::theme::Role;
use hl_core::{Project, SessionId, SessionMeta};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

#[derive(Clone, Debug)]
pub struct State {
    open: bool,
    cursor: usize,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: true,
            cursor: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Reveal(SessionId),
}

enum Row<'a> {
    Project(&'a Project),
    Session(&'a SessionMeta),
}

fn rows(model: &Model) -> Vec<Row<'_>> {
    let mut rows = Vec::new();
    for project in model.projects_newest_first() {
        rows.push(Row::Project(project));
        rows.extend(model.sessions_of(project.id).into_iter().map(Row::Session));
    }
    rows
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new("sidebar.toggle", "Sidebar: show or hide")]
}

pub fn is_open(state: &State) -> bool {
    state.open
}

pub fn captures_input(_state: &State) -> bool {
    false
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.open = prefs.sidebar_open;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.sidebar_open = state.open;
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    let sessions = cx.model.sessions_in_sidebar_order();
    match msg {
        Msg::Command(command) if command.id == "sidebar.toggle" => {
            state.open = !state.open;
            return vec![Action::Effect(Effect::SavePrefs)];
        }
        Msg::Command(_) => {}
        Msg::Reveal(session) => {
            if let Some(index) = sessions.iter().position(|id| *id == session) {
                state.cursor = index;
            }
        }
        Msg::Key(key) => match key.code {
            KeyCode::Down => {
                state.cursor = (state.cursor + 1).min(sessions.len().saturating_sub(1))
            }
            KeyCode::Up => state.cursor = state.cursor.saturating_sub(1),
            KeyCode::Enter => {
                return sessions
                    .get(state.cursor)
                    .map(|session| Action::SelectSession(*session))
                    .into_iter()
                    .collect();
            }
            _ => {}
        },
        Msg::Mouse(mouse) => {
            let Some(area) = cx.layout.sidebar else {
                return Vec::new();
            };
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some(Row::Session(session)) =
                    rows(cx.model).get(usize::from(mouse.row.saturating_sub(area.y)))
            {
                return vec![Action::SelectSession(session.id)];
            }
        }
    }
    Vec::new()
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let theme = cx.theme;
    buf.set_style(area, theme.pair(Role::Text, Role::SidebarBg));
    let usage_height =
        (u16::try_from(cx.model.accounts.len()).unwrap_or(u16::MAX) + 1).min(area.height / 2);
    let tree = Rect::new(area.x, area.y, area.width, area.height - usage_height);
    let usage = Rect::new(area.x, tree.bottom(), area.width, usage_height);
    let width = area.width as usize;
    let sessions = cx.model.sessions_in_sidebar_order();
    let cursor = sessions.get(state.cursor).copied();

    for (y, row) in (tree.y..tree.bottom()).zip(rows(cx.model)) {
        match row {
            Row::Project(project) => {
                buf.set_stringn(
                    area.x,
                    y,
                    format!(" {}", project.name),
                    width,
                    theme.fg(Role::SidebarHeading),
                );
            }
            Row::Session(session) => {
                let (mark, role) = match cx.model.mark(session.id) {
                    StatusMark::Idle => (' ', Role::StatusIdle),
                    StatusMark::Running => ('~', Role::StatusRunning),
                    StatusMark::Waiting => ('?', Role::StatusWaiting),
                    StatusMark::Failed => ('!', Role::StatusFailed),
                    StatusMark::Unread => ('*', Role::StatusUnread),
                };
                let active = cx.model.active == Some(session.id);
                let under_cursor = cx.focus == Focus::Sidebar && cursor == Some(session.id);
                let style = if active || under_cursor {
                    theme.pair(Role::SelectionFg, Role::SelectionBg)
                } else {
                    theme.fg(Role::Text)
                };
                buf.set_style(Rect::new(area.x, y, area.width, 1), style);
                buf.set_stringn(
                    area.x + 2,
                    y,
                    mark.to_string(),
                    1,
                    style.fg(theme.color(role)),
                );
                let badge = cx
                    .model
                    .account(session.account)
                    .map(|account| account.badge())
                    .unwrap_or_default();
                buf.set_stringn(
                    area.x + 4,
                    y,
                    &session.title,
                    width.saturating_sub(8),
                    style,
                );
                buf.set_stringn(
                    area.right().saturating_sub(3),
                    y,
                    badge,
                    2,
                    style.fg(theme.color(Role::TextMuted)),
                );
            }
        }
    }

    if usage.height == 0 {
        return;
    }
    buf.set_stringn(
        usage.x,
        usage.y,
        " Usage",
        width,
        theme.fg(Role::SidebarHeading),
    );
    for (y, account) in (usage.y + 1..usage.bottom()).zip(&cx.model.accounts) {
        let line = format!(
            " {:<15}{}",
            account.display_name(),
            cx.model.usage_summary(account.id)
        );
        buf.set_stringn(usage.x, y, line, width, theme.fg(Role::TextMuted));
    }
}

pub fn view_overlay(_state: &State, _cx: &ViewCx, _area: Rect, _buf: &mut Buffer) {}

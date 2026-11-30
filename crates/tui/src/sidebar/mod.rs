use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::model::{Model, StatusMark};
use crate::prefs::Prefs;
use crate::{theme::Role, ui};
use hl_core::{AccountId, AccountSlot, ProjectId, SessionId, UsageState};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use std::collections::HashSet;

const INITIAL_SESSIONS: usize = 10;

#[derive(Clone, Debug)]
pub struct State {
    open: bool,
    cursor: Option<Row>,
    collapsed: HashSet<ProjectId>,
    expanded: HashSet<ProjectId>,
    menu: Option<Menu>,
    usage_offset: usize,
    by_account: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: true,
            cursor: None,
            collapsed: HashSet::new(),
            expanded: HashSet::new(),
            menu: None,
            usage_offset: 0,
            by_account: false,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Account(AccountId),
    Project(ProjectId),
    Session(SessionId),
    More(ProjectId),
}

#[derive(Clone, Copy, Debug)]
struct Menu {
    target: Row,
    selected: usize,
}

fn rows(state: &State, model: &Model) -> Vec<Row> {
    let mut rows = Vec::new();
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions
            .iter()
            .filter(|meta| !meta.archived)
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        for account in model.session_accounts() {
            rows.push(Row::Account(account.id));
            rows.extend(
                sessions
                    .iter()
                    .filter(|session| session.account == account.id)
                    .map(|session| Row::Session(session.id)),
            );
        }
        return rows;
    }
    for project in model.projects_newest_first() {
        rows.push(Row::Project(project.id));
        if state.collapsed.contains(&project.id) {
            continue;
        }
        let sessions = model.sessions_of(project.id);
        let show_more = sessions.len() > INITIAL_SESSIONS && !state.expanded.contains(&project.id);
        let limit = if show_more {
            INITIAL_SESSIONS
        } else {
            sessions.len()
        };
        rows.extend(
            sessions
                .into_iter()
                .take(limit)
                .map(|session| Row::Session(session.id)),
        );
        if show_more {
            rows.push(Row::More(project.id));
        }
    }
    rows
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("sidebar.toggle", "Sidebar: show or hide"),
        ("sidebar.expand", "Sidebar: expand or collapse a project"),
        ("sidebar.more", "Sidebar: show more sessions"),
        ("sidebar.context", "Sidebar: open the context menu"),
        (
            "sidebar.group",
            "Sidebar: switch between projects and accounts",
        ),
    ]
    .into_iter()
    .map(|(id, title)| CommandSpec::new(id, title))
    .collect()
}

pub fn is_open(state: &State) -> bool {
    state.open
}

pub fn captures_input(state: &State) -> bool {
    state.menu.is_some()
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.open = prefs.sidebar_open;
    state.collapsed = prefs.collapsed_projects.iter().copied().collect();
    state.by_account = prefs.sidebar_by_account;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.sidebar_open = state.open;
    prefs.collapsed_projects = state.collapsed.iter().copied().collect();
    prefs.collapsed_projects.sort_unstable();
    prefs.sidebar_by_account = state.by_account;
}

fn cmd(id: &str, arg: impl ToString) -> Action {
    Action::Command(Command::with_arg(id, arg.to_string()))
}

fn row_command(row: Row) -> Action {
    match row {
        Row::Account(_) => Action::Command(Command::new("accounts.open")),
        Row::Project(project) => cmd("sidebar.expand", project),
        Row::Session(session) => cmd("session.select", session),
        Row::More(project) => cmd("sidebar.more", project),
    }
}

fn cursor(state: &State, rows: &[Row]) -> usize {
    state
        .cursor
        .and_then(|cursor| rows.iter().position(|&row| row == cursor))
        .unwrap_or(0)
}

fn first_visible(cursor: usize, height: u16) -> usize {
    (cursor + 1).saturating_sub(usize::from(height))
}

const NEW_BUTTON: &str = "+ New";

fn content(sidebar: Rect) -> Rect {
    Rect::new(
        sidebar.x,
        sidebar.y,
        sidebar.width.saturating_sub(1),
        sidebar.height,
    )
}

fn title_row(sidebar: Rect) -> Rect {
    let area = content(sidebar);
    Rect::new(area.x, area.y, area.width, area.height.min(1))
}

fn new_button(sidebar: Rect) -> Rect {
    let title = title_row(sidebar);
    let width = (NEW_BUTTON.len() as u16 + 2).min(title.width);
    Rect::new(title.right() - width, title.y, width, title.height)
}

fn areas(sidebar: Rect, accounts: usize) -> (Rect, Rect) {
    let area = content(sidebar);
    let title = area.height.min(1);
    let body = area.height - title;
    let usage = u16::try_from(accounts.saturating_add(1))
        .unwrap_or(u16::MAX)
        .min(body / 2);
    let tree = Rect::new(area.x, area.y + title, area.width, body - usage);
    (tree, Rect::new(area.x, tree.bottom(), area.width, usage))
}

fn menu_items(row: Row) -> &'static [(&'static str, &'static str)] {
    match row {
        Row::Account(_) => &[],
        Row::Session(_) => &[
            ("Rename", "session.rename"),
            ("Archive", "session.archive"),
            ("Delete", "session.delete"),
            ("Copy path", "session.copyPath"),
            ("Fork", "session.fork"),
            ("Open in CLI", "session.openInCli"),
        ],
        Row::Project(_) => &[
            ("New session", "session.new"),
            ("New worktree", "session.newWorktree"),
            ("Open in editor", "project.openInEditor"),
            ("Remove", "project.remove"),
        ],
        Row::More(_) => &[],
    }
}

fn menu_bounds(area: Rect, menu: Menu) -> Rect {
    ui::centered(area, 34, menu_items(menu.target).len() as u16 + 2)
}

fn choose_menu(state: &mut State, menu: Menu) -> Vec<Action> {
    state.menu = None;
    let Some(&(_, id)) = menu_items(menu.target).get(menu.selected) else {
        return Vec::new();
    };
    let action = match menu.target {
        Row::Project(project) => cmd(id, project),
        Row::Session(session) => cmd(id, session),
        Row::Account(_) | Row::More(_) => return Vec::new(),
    };
    vec![action]
}

fn update_menu(state: &mut State, msg: &Msg, cx: &UpdateCx, menu: Menu) -> Option<Vec<Action>> {
    let mut menu = menu;
    match msg {
        Msg::Key(key) => match key.code {
            KeyCode::Esc => state.menu = None,
            KeyCode::Enter => return Some(choose_menu(state, menu)),
            KeyCode::Up => {
                menu.selected = menu.selected.saturating_sub(1);
                state.menu = Some(menu);
            }
            KeyCode::Down => {
                menu.selected =
                    (menu.selected + 1).min(menu_items(menu.target).len().saturating_sub(1));
                state.menu = Some(menu);
            }
            _ => {}
        },
        Msg::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
            let inner = menu_bounds(cx.layout.area, menu).inner(Margin::new(1, 1));
            if ui::contains(inner, mouse.column, mouse.row) {
                menu.selected =
                    first_visible(menu.selected, inner.height) + usize::from(mouse.row - inner.y);
                return Some(choose_menu(state, menu));
            }
            state.menu = None;
        }
        Msg::Mouse(_) => {}
        _ => return None,
    }
    Some(Vec::new())
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    if let Some(menu) = state.menu
        && let Some(actions) = update_menu(state, &msg, cx, menu)
    {
        return actions;
    }
    let rows = rows(state, cx.model);
    let selected = cursor(state, &rows);
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "sidebar.toggle" if cx.layout.sidebar_can_open => {
                state.open = !state.open;
                return vec![Action::Effect(Effect::SavePrefs)];
            }
            "sidebar.group" => {
                state.by_account = !state.by_account;
                state.cursor = cx.model.active.map(Row::Session);
                return vec![Action::Effect(Effect::SavePrefs)];
            }
            "sidebar.expand" | "sidebar.more" => {
                let project = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or_else(|| match rows.get(selected)? {
                        Row::Account(_) => None,
                        Row::Project(project) | Row::More(project) => Some(*project),
                        Row::Session(session) => {
                            cx.model.session(*session).map(|meta| meta.project)
                        }
                    });
                if let Some(project) = project.filter(|&id| cx.model.project(id).is_some()) {
                    if command.id == "sidebar.more" {
                        state.expanded.insert(project);
                        if state.cursor == Some(Row::More(project))
                            && let Some(session) =
                                cx.model.sessions_of(project).get(INITIAL_SESSIONS)
                        {
                            state.cursor = Some(Row::Session(session.id));
                        }
                    } else {
                        if !state.collapsed.remove(&project) {
                            state.collapsed.insert(project);
                        }
                        state.cursor = Some(Row::Project(project));
                        return vec![Action::Effect(Effect::SavePrefs)];
                    }
                }
            }
            "sidebar.context" if cx.layout.sidebar.is_some() => {
                if let Some(&target) = rows.get(selected)
                    && !menu_items(target).is_empty()
                {
                    state.menu = Some(Menu {
                        target,
                        selected: 0,
                    });
                }
            }
            _ => {}
        },
        Msg::Reveal(session) => {
            let row = Row::Session(session);
            state.cursor = rows.contains(&row).then_some(row).or_else(|| {
                cx.model
                    .session(session)
                    .map(|meta| Row::Project(meta.project))
            });
        }
        Msg::Key(key) => match key.code {
            KeyCode::Down => {
                state.cursor = rows
                    .get((selected + 1).min(rows.len().saturating_sub(1)))
                    .copied()
            }
            KeyCode::Up => state.cursor = rows.get(selected.saturating_sub(1)).copied(),
            KeyCode::Home => state.cursor = rows.first().copied(),
            KeyCode::End => state.cursor = rows.last().copied(),
            KeyCode::Esc => return vec![Action::Focus(Focus::Composer)],
            KeyCode::Char('?') => return vec![Action::Command(Command::new("help.open"))],
            KeyCode::Left | KeyCode::Right => {
                let project = match rows.get(selected) {
                    Some(Row::Project(project) | Row::More(project)) => Some(*project),
                    Some(Row::Session(session)) => cx.model.session(*session).map(|m| m.project),
                    _ => None,
                };
                if let Some(project) = project {
                    let collapsed = state.collapsed.contains(&project);
                    if collapsed == (key.code == KeyCode::Right) {
                        return vec![cmd("sidebar.expand", project)];
                    }
                    state.cursor = Some(Row::Project(project));
                }
            }
            KeyCode::Enter => {
                return rows
                    .get(selected)
                    .copied()
                    .map(row_command)
                    .into_iter()
                    .collect();
            }
            _ => {}
        },
        Msg::Mouse(mouse) => {
            let Some(area) = cx.layout.sidebar else {
                return Vec::new();
            };
            let (tree, usage) = areas(area, cx.model.usage_accounts().count());
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && ui::contains(new_button(area), mouse.column, mouse.row)
            {
                return vec![Action::Command(Command::new("session.new"))];
            }
            if ui::contains(usage, mouse.column, mouse.row) {
                match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        state.usage_offset = state.usage_offset.saturating_sub(1)
                    }
                    MouseEventKind::ScrollDown => {
                        let limit = cx
                            .model
                            .usage_accounts()
                            .count()
                            .saturating_sub(usize::from(usage.height.saturating_sub(1)));
                        state.usage_offset = (state.usage_offset + 1).min(limit);
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        return vec![Action::Command(Command::new("usage.open"))];
                    }
                    _ => {}
                }
            } else if ui::contains(tree, mouse.column, mouse.row) {
                let index = first_visible(selected, tree.height) + usize::from(mouse.row - tree.y);
                match (mouse.kind, rows.get(index).copied()) {
                    (MouseEventKind::Down(MouseButton::Left), Some(row)) => {
                        state.cursor = Some(row);
                        return vec![row_command(row)];
                    }
                    (MouseEventKind::Down(MouseButton::Right), Some(row)) => {
                        state.cursor = Some(row);
                        return vec![Action::Command(Command::new("sidebar.context"))];
                    }
                    (MouseEventKind::ScrollUp, _) => {
                        state.cursor = rows.get(selected.saturating_sub(3)).copied()
                    }
                    (MouseEventKind::ScrollDown, _) => {
                        state.cursor = rows
                            .get((selected + 3).min(rows.len().saturating_sub(1)))
                            .copied();
                    }
                    _ => {}
                }
            }
        }
    }
    Vec::new()
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let theme = cx.theme;
    buf.set_style(area, theme.pair(Role::Text, Role::SidebarBg));
    let focused_pane = cx.focus == Focus::Sidebar;
    let edge = if focused_pane {
        theme.fg(Role::BorderFocus)
    } else {
        theme.fg(Role::Border)
    };
    for y in area.y..area.bottom() {
        buf.set_stringn(area.right() - 1, y, "│", 1, edge);
    }
    let title = title_row(area);
    if !title.is_empty() {
        let heading = if focused_pane {
            theme.fg(Role::Accent).add_modifier(Modifier::BOLD)
        } else {
            theme.fg(Role::SidebarHeading).add_modifier(Modifier::BOLD)
        };
        buf.set_stringn(
            title.x,
            title.y,
            " Chats",
            usize::from(title.width),
            heading,
        );
        let button = new_button(area);
        if button.x > title.x + 7 {
            buf.set_stringn(
                button.x,
                button.y,
                format!(" {NEW_BUTTON} "),
                usize::from(button.width),
                theme.fg(Role::Accent),
            );
        }
    }
    let (tree, usage) = areas(area, cx.model.usage_accounts().count());
    let area = content(area);
    let rows = rows(state, cx.model);
    let selected = cursor(state, &rows);
    let first = first_visible(selected, tree.height);
    let width = usize::from(area.width);
    for (y, (index, row)) in (tree.y..tree.bottom()).zip(rows.into_iter().enumerate().skip(first)) {
        let focused = cx.focus == Focus::Sidebar && selected == index;
        let active = matches!(row, Row::Session(session) if cx.model.active == Some(session));
        let style = if focused || active {
            theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(tree.x, y, tree.width, 1), style);
        match row {
            Row::Account(account) => {
                if let Some(account) = cx.model.account(account) {
                    buf.set_stringn(
                        area.x,
                        y,
                        format!(" {}", account.display_name()),
                        width,
                        style.fg(theme.color(Role::SidebarHeading)),
                    );
                }
            }
            Row::Project(project) => {
                if let Some(project) = cx.model.project(project) {
                    let caret = if state.collapsed.contains(&project.id) {
                        '▸'
                    } else {
                        '▾'
                    };
                    buf.set_stringn(
                        area.x,
                        y,
                        format!(" {caret} {}", project.name),
                        width,
                        style.fg(theme.color(Role::SidebarHeading)),
                    );
                }
            }
            Row::Session(session) => {
                let Some(session) = cx.model.session(session) else {
                    continue;
                };
                let (mark, role) = match cx.model.mark(session.id) {
                    StatusMark::Idle => (' ', Role::StatusIdle),
                    StatusMark::Running => ('●', Role::StatusRunning),
                    StatusMark::Waiting => ('?', Role::StatusWaiting),
                    StatusMark::Failed => ('!', Role::StatusFailed),
                    StatusMark::Unread => ('•', Role::StatusUnread),
                };
                buf.set_stringn(
                    area.x + 2,
                    y,
                    mark.to_string(),
                    1,
                    style.fg(theme.color(role)),
                );
                buf.set_stringn(
                    area.x + 4,
                    y,
                    &session.title,
                    width.saturating_sub(14),
                    style,
                );
                let badge = cx
                    .model
                    .account(session.account)
                    .map(|account| account.badge())
                    .unwrap_or_default();
                buf.set_stringn(
                    area.right() - 9,
                    y,
                    badge,
                    2,
                    style.fg(theme.color(Role::TextMuted)),
                );
                buf.set_stringn(
                    area.right() - 6,
                    y,
                    age(cx.model, session.updated_at),
                    5,
                    style.fg(theme.color(Role::TextFaint)),
                );
            }
            Row::More(_) => {
                buf.set_stringn(
                    area.x + 4,
                    y,
                    "Show more",
                    width.saturating_sub(4),
                    style.fg(theme.color(Role::Accent)),
                );
            }
        }
    }
    view_usage(state, cx, usage, buf);
}

fn age(model: &Model, time: chrono::DateTime<chrono::Utc>) -> String {
    let elapsed = (model.now - time).num_minutes().max(0);
    match elapsed {
        0..=59 => format!("{elapsed}m"),
        60..=1439 => format!("{}h", elapsed / 60),
        _ => format!("{}d", elapsed / 1440),
    }
}

fn view_usage(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let theme = cx.theme;
    let width = usize::from(area.width);
    buf.set_stringn(
        area.x,
        area.y,
        " Usage",
        width,
        theme.fg(Role::SidebarHeading),
    );
    let mut accounts: Vec<_> = cx.model.usage_accounts().collect();
    let peak = |id| {
        cx.model
            .usage
            .get(&id)
            .and_then(hl_core::UsageState::peak_pct)
    };
    let live = accounts
        .iter()
        .any(|account| AccountSlot::for_id(account.id).is_some());
    if !live {
        accounts.sort_by(|left, right| {
            peak(right.id)
                .unwrap_or(-1.0)
                .total_cmp(&peak(left.id).unwrap_or(-1.0))
        });
    }
    let offset = state.usage_offset.min(
        accounts
            .len()
            .saturating_sub(usize::from(area.height.saturating_sub(1))),
    );
    for (y, account) in (area.y + 1..area.bottom()).zip(accounts.into_iter().skip(offset)) {
        let (label_end, _) = buf.set_stringn(
            area.x,
            y,
            format!(" {}", account.display_name()),
            width.min(16),
            theme.fg(Role::TextMuted),
        );
        if let Some(pct) = peak(account.id) {
            let filled = (pct.clamp(0.0, 100.0) / 20.0).round() as usize;
            let bar = format!("{}{}", "█".repeat(filled), "░".repeat(5 - filled));
            let role = if pct >= 85.0 {
                Role::UsageHigh
            } else if pct >= 60.0 {
                Role::UsageMid
            } else {
                Role::UsageLow
            };
            buf.set_stringn(area.x + 17, y, bar, 5, theme.fg(role));
            let stale = live
                && matches!(
                    cx.model.usage.get(&account.id),
                    Some(UsageState::Stale { .. })
                );
            let mark = if stale { "~" } else { "" };
            buf.set_stringn(
                area.x + 23,
                y,
                format!("{mark}{pct:.0}%"),
                8,
                theme.fg(Role::TextMuted),
            );
        } else {
            let x = label_end + 1;
            buf.set_stringn(
                x,
                y,
                cx.model.usage_summary(account.id),
                usize::from(area.right().saturating_sub(x)),
                theme.fg(Role::TextFaint),
            );
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(menu) = state.menu else {
        return;
    };
    let Some(inner) = ui::panel(menu_bounds(area, menu), buf, "Actions", cx.theme) else {
        return;
    };
    let first = first_visible(menu.selected, inner.height);
    for (y, (index, &(title, _))) in
        (inner.y..inner.bottom()).zip(menu_items(menu.target).iter().enumerate().skip(first))
    {
        let style = if index == menu.selected {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        buf.set_stringn(inner.x, y, format!(" {title}"), inner.width as usize, style);
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{Action, Effect, update};
    use crate::commands::Command;
    use crate::testing::{booted, press, render};
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};

    #[test]
    fn the_sidebar_expands_projects_and_dispatches_session_menu_commands() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let mouse = |button, row| {
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(button),
                column: 6,
                row,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert!(render(&state).starts_with(" Chats"));
        assert_eq!(
            update(&mut state, mouse(MouseButton::Left, 1)),
            vec![Effect::SavePrefs]
        );
        assert!(
            render(&state)
                .lines()
                .nth(1)
                .unwrap()
                .starts_with(" ▸ hyperlattice")
        );
        assert!(!render(&state).contains("tui-plan"));
        assert_eq!(state.prefs().collapsed_projects.len(), 1);
        update(&mut state, mouse(MouseButton::Left, 1));
        update(&mut state, mouse(MouseButton::Right, 2));
        assert!(render(&state).contains("Copy path"));
        for _ in 0..3 {
            press(&mut state, "down");
        }
        let path = state
            .model
            .active_session()
            .unwrap()
            .cwd
            .display()
            .to_string();
        assert_eq!(press(&mut state, "enter"), vec![Effect::CopyText(path)]);
        let screen = render(&state);
        let row = screen
            .lines()
            .position(|line| line.contains("Show more"))
            .unwrap();
        update(&mut state, mouse(MouseButton::Left, row as u16));
        assert!(render(&state).contains("redirects"));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        assert!(state.prefs().sidebar_by_account);
        assert!(render(&state).contains(" Claude main"));
    }
}

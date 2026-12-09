use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::model::{
    Model, StatusMark, group_case, normalize_group_name, normalize_tag, session_group_key,
};
use crate::picker::{self, Kind, Purpose, Spec};
use crate::prefs::Prefs;
use crate::{theme::Role, ui};
use hl_core::{
    AccountId, AccountSlot, EngineCommand, Notice, NoticeLevel, ProjectId, SessionId,
    SessionStatus, UsageState,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use unicode_width::UnicodeWidthStr;

const INITIAL_SESSIONS: usize = 10;
const ARCHIVE_READ: &str = "archive-read";

#[derive(Clone, Debug)]
pub struct State {
    open: bool,
    cursor: Option<Row>,
    collapsed: HashSet<ProjectId>,
    expanded: HashSet<ProjectId>,
    pinned: HashSet<SessionId>,
    tag_filter: Option<String>,
    group_filter: Option<String>,
    menu: Option<Menu>,
    usage_offset: usize,
    by_account: bool,
    by_group: bool,
    collapsed_groups: HashSet<u64>,
    expanded_groups: HashSet<u64>,
    pinned_groups: HashSet<u64>,
    filter: String,
    shape_revision: u64,
    rows_cache: RefCell<Option<RowsCache>>,
    order_cache: RefCell<Option<OrderCache>>,
    cursor_cache: RefCell<Option<CursorCache>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: true,
            cursor: None,
            collapsed: HashSet::new(),
            expanded: HashSet::new(),
            pinned: HashSet::new(),
            tag_filter: None,
            group_filter: None,
            menu: None,
            usage_offset: 0,
            by_account: false,
            by_group: false,
            collapsed_groups: HashSet::new(),
            expanded_groups: HashSet::new(),
            pinned_groups: HashSet::new(),
            filter: String::new(),
            shape_revision: 0,
            rows_cache: RefCell::new(None),
            order_cache: RefCell::new(None),
            cursor_cache: RefCell::new(None),
        }
    }
}

#[derive(Clone, Debug)]
struct RowsCache {
    model_revision: (u64, u64),
    shape_revision: u64,
    rows: Rc<Vec<Row>>,
}

#[derive(Clone, Debug)]
struct OrderCache {
    model_revision: (u64, u64),
    shape_revision: u64,
    by_account: bool,
    by_group: bool,
    sessions: Rc<Vec<SessionId>>,
}

#[derive(Clone, Copy, Debug)]
struct CursorCache {
    model_revision: (u64, u64),
    shape_revision: u64,
    cursor: Row,
    index: usize,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Reveal(SessionId),
    Picked { tag: String, value: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Account(AccountId),
    Project(ProjectId),
    Group(u64),
    Session(SessionId),
    More(ProjectId),
    MoreGroup(u64),
}

#[derive(Clone, Copy, Debug)]
struct Menu {
    target: Row,
    selected: usize,
}

pub(crate) fn set_pinned(state: &mut State, session: SessionId, pinned: bool) {
    let changed = if pinned {
        state.pinned.insert(session)
    } else {
        state.pinned.remove(&session)
    };
    if changed {
        state.shape_revision += 1;
    }
}

pub(crate) fn set_group_pinned(state: &mut State, group: u64, pinned: bool) {
    let changed = if pinned {
        state.pinned_groups.insert(group)
    } else {
        state.pinned_groups.remove(&group)
    };
    if changed {
        state.shape_revision += 1;
    }
}

fn pinned_first<'a>(
    state: &State,
    sessions: impl IntoIterator<Item = &'a hl_core::SessionMeta>,
) -> Vec<&'a hl_core::SessionMeta> {
    let mut pinned = Vec::new();
    let mut rest = Vec::new();
    for session in sessions {
        if state.pinned.contains(&session.id) {
            pinned.push(session);
        } else {
            rest.push(session);
        }
    }
    pinned.extend(rest);
    pinned
}

fn sessions_by_custom_group<'a>(
    state: &State,
    model: &'a Model,
) -> Vec<(u64, String, Vec<&'a hl_core::SessionMeta>)> {
    let mut sessions: Vec<_> = model
        .sessions()
        .filter(|meta| !meta.archived && !model.is_snoozed(meta.id))
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    let sessions = pinned_first(state, sessions);
    let mut grouped: BTreeMap<String, (String, Vec<&'a hl_core::SessionMeta>)> = BTreeMap::new();
    let mut ungrouped = Vec::new();
    for session in sessions {
        if let Some(group) = model.session_group(session.id) {
            let folded = group_case(group);
            grouped
                .entry(folded)
                .or_insert_with(|| (group.to_owned(), Vec::new()))
                .1
                .push(session);
        } else {
            ungrouped.push(session);
        }
    }
    let mut out: Vec<_> = grouped
        .into_values()
        .map(|(name, sessions)| (session_group_key(&name), name, sessions))
        .collect();
    if !ungrouped.is_empty() {
        out.push((0, "Ungrouped".to_owned(), ungrouped));
    }
    let (pinned, unpinned): (Vec<_>, Vec<_>) = out
        .into_iter()
        .partition(|(key, _, _)| *key != 0 && state.pinned_groups.contains(key));
    pinned.into_iter().chain(unpinned).collect()
}

pub(crate) fn shape_revision(state: &State) -> u64 {
    state.shape_revision
}

fn has_sidebar_filter(state: &State) -> bool {
    state.tag_filter.is_some() || state.group_filter.is_some()
}

fn matches_filter(state: &State, model: &Model, session: SessionId) -> bool {
    state
        .tag_filter
        .as_deref()
        .is_none_or(|tag| model.has_tag(session, tag))
        && state
            .group_filter
            .as_deref()
            .is_none_or(|group| model.has_group(session, group))
}

pub fn all_sessions_in_order(state: &State, model: &Model) -> Vec<hl_core::SessionId> {
    sessions_in_order_filtered(state, model, false)
}

pub fn sessions_in_order(state: &State, model: &Model) -> Rc<Vec<hl_core::SessionId>> {
    let model_revision = model.sidebar_revisions();
    if let Some(cache) = state.order_cache.borrow().as_ref()
        && cache.model_revision == model_revision
        && cache.shape_revision == state.shape_revision
        && cache.by_account == state.by_account
        && cache.by_group == state.by_group
    {
        return Rc::clone(&cache.sessions);
    }
    let ordered = Rc::new(uncached_sessions_in_order(state, model));
    *state.order_cache.borrow_mut() = Some(OrderCache {
        model_revision,
        shape_revision: state.shape_revision,
        by_account: state.by_account,
        by_group: state.by_group,
        sessions: Rc::clone(&ordered),
    });
    ordered
}

fn uncached_sessions_in_order(state: &State, model: &Model) -> Vec<hl_core::SessionId> {
    sessions_in_order_filtered(state, model, true)
}

fn sessions_in_order_filtered(
    state: &State,
    model: &Model,
    apply_filter: bool,
) -> Vec<hl_core::SessionId> {
    let keep = |session: SessionId| !apply_filter || matches_filter(state, model, session);
    if state.by_group {
        return sessions_by_custom_group(state, model)
            .into_iter()
            .flat_map(|(_, _, sessions)| sessions)
            .map(|session| session.id)
            .filter(|session| keep(*session))
            .collect();
    }
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .filter(|meta| !meta.archived && !model.is_snoozed(meta.id) && keep(meta.id))
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let sessions = pinned_first(state, sessions);
        let mut ordered = Vec::new();
        for account in model.session_accounts() {
            ordered.extend(
                sessions
                    .iter()
                    .filter(|session| session.account == account.id)
                    .map(|session| session.id),
            );
        }
        let grouped: HashSet<_> = ordered.iter().copied().collect();
        ordered.extend(
            model
                .projects_newest_first()
                .into_iter()
                .flat_map(|project| pinned_first(state, model.sessions_of(project.id)))
                .map(|session| session.id)
                .filter(|session| {
                    !model.is_snoozed(*session) && keep(*session) && !grouped.contains(session)
                }),
        );
        return ordered;
    }
    model
        .projects_newest_first()
        .into_iter()
        .flat_map(|project| pinned_first(state, model.sessions_of(project.id)))
        .map(|session| session.id)
        .filter(|session| !model.is_snoozed(*session) && keep(*session))
        .collect()
}

fn filter_case(value: &str) -> String {
    crate::text::search_key(value)
}

fn uncached_rows(state: &State, model: &Model) -> Vec<Row> {
    let query = filter_case(state.filter.trim());
    let text_filtering = !query.is_empty();
    let filtering = text_filtering || state.tag_filter.is_some() || state.group_filter.is_some();
    let matches = |session: &hl_core::SessionMeta| {
        !model.is_snoozed(session.id)
            && (!text_filtering
                || filter_case(&session.title).contains(&query)
                || model
                    .project(session.project)
                    .is_some_and(|project| filter_case(&project.name).contains(&query))
                || model
                    .account(session.account)
                    .is_some_and(|account| filter_case(&account.display_name()).contains(&query))
                || model
                    .session_group(session.id)
                    .is_some_and(|group| filter_case(group).contains(&query)))
            && matches_filter(state, model, session.id)
    };
    let mut rows = Vec::new();
    if state.by_group {
        for (key, name, sessions) in sessions_by_custom_group(state, model) {
            if filtering {
                let matching: Vec<_> = sessions
                    .into_iter()
                    .filter(|session| matches(session))
                    .collect();
                if matching.is_empty() {
                    continue;
                }
                rows.push(Row::Group(key));
                rows.extend(matching.into_iter().map(|session| Row::Session(session.id)));
                continue;
            }
            rows.push(Row::Group(key));
            if state.collapsed_groups.contains(&key) {
                continue;
            }
            let pinned = sessions
                .iter()
                .take_while(|session| state.pinned.contains(&session.id))
                .count();
            let initial = pinned.max(INITIAL_SESSIONS);
            let show_more = sessions.len() > initial && !state.expanded_groups.contains(&key);
            let limit = if show_more { initial } else { sessions.len() };
            rows.extend(
                sessions
                    .into_iter()
                    .take(limit)
                    .map(|session| Row::Session(session.id)),
            );
            if show_more {
                rows.push(Row::MoreGroup(key));
            }
            let _ = name;
        }
        return rows;
    }
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .filter(|meta| !meta.archived && !model.is_snoozed(meta.id))
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let sessions = pinned_first(state, sessions);
        for account in model.session_accounts() {
            let matching: Vec<_> = sessions
                .iter()
                .filter(|session| session.account == account.id && matches(session))
                .collect();
            if filtering && matching.is_empty() {
                continue;
            }
            rows.push(Row::Account(account.id));
            rows.extend(matching.into_iter().map(|session| Row::Session(session.id)));
        }
        return rows;
    }
    let groups = model.sessions_by_project_newest_first();
    rows.reserve(
        groups
            .iter()
            .map(|(_, sessions)| 1 + sessions.len().min(INITIAL_SESSIONS + 1))
            .sum(),
    );
    for (project, sessions) in groups {
        let sessions: Vec<_> = sessions
            .into_iter()
            .filter(|session| !model.is_snoozed(session.id))
            .collect();
        if filtering {
            let matching: Vec<_> = sessions
                .into_iter()
                .filter(|session| matches(session))
                .collect();
            if matching.is_empty() {
                continue;
            }
            rows.push(Row::Project(project.id));
            rows.extend(matching.into_iter().map(|session| Row::Session(session.id)));
            continue;
        }
        rows.push(Row::Project(project.id));
        if state.collapsed.contains(&project.id) {
            continue;
        }
        let (sessions, pinned) = if state.pinned.is_empty() {
            (sessions, 0)
        } else {
            let sessions = pinned_first(state, sessions);
            let pinned = sessions
                .iter()
                .take_while(|session| state.pinned.contains(&session.id))
                .count();
            (sessions, pinned)
        };
        let initial = pinned.max(INITIAL_SESSIONS);
        let show_more = sessions.len() > initial && !state.expanded.contains(&project.id);
        let limit = if show_more { initial } else { sessions.len() };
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

fn rows(state: &State, model: &Model) -> Rc<Vec<Row>> {
    let model_revision = model.sidebar_revisions();
    let shape_revision = state.shape_revision;
    let cached = state.rows_cache.borrow().as_ref().and_then(|cache| {
        (cache.model_revision == model_revision && cache.shape_revision == shape_revision)
            .then(|| Rc::clone(&cache.rows))
    });
    if let Some(rows) = cached {
        return rows;
    }

    let rows = Rc::new(uncached_rows(state, model));
    *state.rows_cache.borrow_mut() = Some(RowsCache {
        model_revision,
        shape_revision,
        rows: Rc::clone(&rows),
    });
    rows
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("sidebar.toggle", "Sidebar: show or hide"),
        ("sidebar.expand", "Sidebar: expand or collapse a project"),
        ("sidebar.more", "Sidebar: show more sessions"),
        ("sidebar.pin", "Sidebar: pin or unpin the active chat"),
        ("sidebar.context", "Sidebar: open the context menu"),
        (
            "sidebar.group",
            "Sidebar: switch project, account, or custom-group view",
        ),
        ("sidebar.filter", "Sidebar: filter chats"),
        ("sidebar.clearFilter", "Sidebar: clear the chat filter"),
        ("sidebar.archiveRead", "Sidebar: archive read idle chats"),
        ("sidebar.filterTag", "Sidebar: filter chats by tag"),
        (
            "sidebar.filterGroup",
            "Sidebar: filter chats by custom group",
        ),
        ("sidebar.pinGroup", "Sidebar: pin or unpin a custom group"),
        (
            "sidebar.snoozeGroup",
            "Sidebar: snooze every chat in a custom group",
        ),
        (
            "sidebar.wakeGroup",
            "Sidebar: wake every snoozed chat in a custom group",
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
    state.collapsed_groups = prefs.collapsed_groups.iter().copied().collect();
    state.pinned_groups = prefs.pinned_groups.iter().copied().collect();
    state.pinned = prefs.pinned_sessions.iter().copied().collect();
    state.by_group = prefs.sidebar_by_group;
    state.by_account = prefs.sidebar_by_account && !state.by_group;
    state.shape_revision += 1;
}

pub fn canonicalize_group_filter(state: &mut State, group: &str) {
    if state
        .group_filter
        .as_deref()
        .is_some_and(|filter| group_case(filter) == group_case(group) && filter != group)
    {
        state.group_filter = Some(group.to_owned());
        state.shape_revision += 1;
    }
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.sidebar_open = state.open;
    prefs.collapsed_projects = state.collapsed.iter().copied().collect();
    prefs.collapsed_projects.sort_unstable();
    prefs.collapsed_groups = state.collapsed_groups.iter().copied().collect();
    prefs.collapsed_groups.sort_unstable();
    prefs.pinned_groups = state.pinned_groups.iter().copied().collect();
    prefs.pinned_groups.sort_unstable();
    prefs.pinned_sessions = state.pinned.iter().copied().collect();
    prefs.pinned_sessions.sort_unstable();
    prefs.sidebar_by_account = state.by_account;
    prefs.sidebar_by_group = state.by_group;
}

fn cmd(id: &str, arg: impl ToString) -> Action {
    Action::Command(Command::with_arg(id, arg.to_string()))
}

fn notify(level: NoticeLevel, text: impl Into<String>) -> Action {
    Action::Notify(Notice {
        level,
        text: text.into(),
    })
}

fn chats(count: usize) -> String {
    if count == 1 {
        "1 chat".to_owned()
    } else {
        format!("{count} chats")
    }
}

fn read_idle_chats(state: &State, cx: &UpdateCx) -> Vec<SessionId> {
    let model = cx.model;
    model
        .sessions()
        .filter(|meta| !meta.archived)
        .map(|meta| meta.id)
        .filter(|&id| {
            model.status_of(id) == SessionStatus::Idle
                && model.attention(id).is_none()
                && !model.unread.contains(&id)
                && !model.attention_pending.contains(&id)
                && model.active != Some(id)
                && cx.active != Some(id)
                && !state.pinned.contains(&id)
        })
        .collect()
}

fn no_read_idle_chats() -> Vec<Action> {
    vec![notify(NoticeLevel::Info, "No read idle chats to archive.")]
}

fn confirm_archive_read(state: &State, cx: &UpdateCx) -> Vec<Action> {
    let candidates = read_idle_chats(state, cx);
    if candidates.is_empty() {
        return no_read_idle_chats();
    }
    vec![Action::OpenPicker(picker::Spec {
        title: format!(
            "Archive {} read idle {}?",
            candidates.len(),
            if candidates.len() == 1 {
                "chat"
            } else {
                "chats"
            }
        ),
        kind: picker::Kind::List(vec![
            picker::Item::new("cancel", "Cancel"),
            picker::Item::new(
                candidates
                    .iter()
                    .map(SessionId::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
                "Archive them",
            ),
        ]),
        purpose: Purpose::Module {
            owner: "sidebar",
            tag: ARCHIVE_READ.into(),
        },
    })]
}

fn archive_read(state: &State, cx: &UpdateCx, confirmed: &str) -> Vec<Action> {
    let confirmed: HashSet<SessionId> = confirmed
        .split(',')
        .filter_map(|id| id.parse().ok())
        .collect();
    let candidates: Vec<_> = read_idle_chats(state, cx)
        .into_iter()
        .filter(|session| confirmed.contains(session))
        .collect();
    if candidates.is_empty() {
        return no_read_idle_chats();
    }
    let count = candidates.len();
    let undo_ops: Vec<crate::app::UndoOp> = candidates
        .iter()
        .map(|session| crate::app::UndoOp::Unarchive { session: *session })
        .collect();
    let mut actions: Vec<Action> = candidates
        .into_iter()
        .map(|session| Action::Effect(Effect::Engine(EngineCommand::ArchiveSession { session })))
        .collect();
    actions.push(notify(
        NoticeLevel::Success,
        format!("Archived {}. Ctrl+Z undoes this.", chats(count)),
    ));
    actions.push(crate::app::Action::RecordUndo {
        label: format!("archive of {}", chats(count)),
        ops: undo_ops,
    });
    actions
}

fn row_command(row: Row) -> Action {
    match row {
        Row::Account(_) => Action::Command(Command::new("accounts.open")),
        Row::Project(project) => cmd("sidebar.expand", project),
        Row::Group(group) => cmd("sidebar.expand", format!("group:{group}")),
        Row::Session(session) => cmd("session.select", session),
        Row::More(project) => cmd("sidebar.more", project),
        Row::MoreGroup(group) => cmd("sidebar.more", format!("group:{group}")),
    }
}

fn cursor(state: &State, model: &Model, rows: &[Row]) -> usize {
    let model_revision = model.sidebar_revisions();
    let shape_revision = state.shape_revision;
    if let Some(cursor) = state.cursor
        && let Some(cache) = *state.cursor_cache.borrow()
        && cache.model_revision == model_revision
        && cache.shape_revision == shape_revision
        && cache.cursor == cursor
    {
        return cache.index.min(rows.len().saturating_sub(1));
    }
    let index = state
        .cursor
        .and_then(|cursor| rows.iter().position(|&row| row == cursor))
        .unwrap_or(0);
    if let Some(cursor) = state.cursor {
        *state.cursor_cache.borrow_mut() = Some(CursorCache {
            model_revision,
            shape_revision,
            cursor,
            index,
        });
    }
    index
}

fn first_visible(cursor: usize, height: u16) -> usize {
    (cursor + 1).saturating_sub(usize::from(height))
}

const NEW_BUTTON: &str = "+";
const COLLAPSE_BUTTON: &str = "«";
const FULL_CHROME_HEIGHT: u16 = 16;
const LINKS: [(&str, &str, Option<&str>); 1] = [("≡ Settings", "settings.open", None)];

fn content(sidebar: Rect) -> Rect {
    Rect::new(
        sidebar.x,
        sidebar.y,
        sidebar.width.saturating_sub(1),
        sidebar.height,
    )
}

struct Areas {
    title: Rect,
    filter: Rect,
    tree: Rect,
    usage: Rect,
    links: Rect,
    rules: [Rect; 2],
}

fn areas(sidebar: Rect, accounts: usize, filtered: bool) -> Areas {
    let area = content(sidebar);
    let full = area.height >= FULL_CHROME_HEIGHT;
    let top = if full { 2 } else { area.height.min(1) };
    let links = if full { LINKS.len() as u16 } else { 0 };
    let links_rule = u16::from(full);
    let usage_rule = u16::from(full && accounts > 0);
    let body = area.height - top - links - links_rule - usage_rule;
    let usage = u16::try_from(accounts.saturating_add(1))
        .unwrap_or(u16::MAX)
        .min(body / 2);
    let row = |y: u16, height: u16| Rect::new(area.x, y, area.width, height);
    let tree_height = body - usage;
    let filter_height = u16::from(filtered && tree_height >= 2);
    let filter = row(area.y + top, filter_height);
    let tree = row(area.y + top + filter_height, tree_height - filter_height);
    let links = row(area.bottom() - links, links);
    Areas {
        title: row(area.y, top.min(1)),
        filter,
        tree,
        usage: row(tree.bottom() + usage_rule, usage),
        links,
        rules: [
            row(tree.bottom(), usage_rule),
            row(links.y - links_rule, links_rule),
        ],
    }
}

fn collapse_button(title: Rect) -> Rect {
    let width = 3.min(title.width);
    Rect::new(title.right() - width, title.y, width, title.height)
}

fn new_button(title: Rect) -> Rect {
    let right = collapse_button(title).x;
    let width = (NEW_BUTTON.len() as u16 + 2).min(right - title.x);
    Rect::new(right - width, title.y, width, title.height)
}

fn plus_column(tree: Rect) -> u16 {
    tree.right().saturating_sub(2)
}

fn menu_items(row: Row) -> &'static [(&'static str, &'static str)] {
    match row {
        Row::Account(_) => &[],
        Row::Session(_) => &[
            ("Pin or unpin", "sidebar.pin"),
            ("Snooze or wake", "session.snooze"),
            ("Rename", "session.rename"),
            ("Archive", "session.archive"),
            ("Delete", "session.delete"),
            ("Copy path", "session.copyPath"),
            ("Fork", "session.fork"),
            ("Open in CLI", "session.openInCli"),
            ("Tag", "session.tag"),
            ("Group", "session.group"),
        ],
        Row::Project(_) => &[
            ("New session", "session.new"),
            ("New worktree", "session.newWorktree"),
            ("Open in editor", "project.openInEditor"),
            ("Remove", "project.remove"),
        ],
        Row::Group(0) => &[],
        Row::Group(_) => &[
            ("Pin or unpin group", "sidebar.pinGroup"),
            ("Snooze group", "sidebar.snoozeGroup"),
            ("Wake group", "sidebar.wakeGroup"),
        ],
        Row::More(_) | Row::MoreGroup(_) => &[],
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
        Row::Group(group) => cmd(id, format!("group:{group}")),
        Row::Account(_) | Row::More(_) | Row::MoreGroup(_) => return Vec::new(),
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

fn set_filter(state: &mut State, value: &str) -> Vec<Action> {
    let value = value.trim().to_owned();
    let clearing = value.is_empty();
    if state.filter != value {
        state.filter = value;
        state.shape_revision += 1;
        state.cursor = None;
    }
    if clearing {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Cleared the chat filter.".into(),
        })];
    }
    Vec::new()
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    if let Some(menu) = state.menu
        && let Some(actions) = update_menu(state, &msg, cx, menu)
    {
        return actions;
    }
    let rows = rows(state, cx.model);
    let selected = cursor(state, cx.model, &rows);
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "sidebar.toggle" if cx.layout.sidebar_can_open => {
                state.open = !state.open;
                return vec![Action::Effect(Effect::SavePrefs)];
            }
            "sidebar.group" => {
                if state.by_group {
                    state.by_group = false;
                } else if state.by_account {
                    state.by_account = false;
                    state.by_group = true;
                } else {
                    state.by_account = true;
                }
                state.shape_revision += 1;
                state.cursor = cx.model.active.map(Row::Session);
                return vec![Action::Effect(Effect::SavePrefs)];
            }
            "sidebar.filterTag" => match command.arg.as_deref() {
                Some(arg) => {
                    let trimmed = arg.trim();
                    if trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("all")
                        || trimmed.eq_ignore_ascii_case("clear")
                    {
                        if state.tag_filter.take().is_some() {
                            state.shape_revision += 1;
                        }
                    } else if let Some(tag) = normalize_tag(trimmed) {
                        state.tag_filter = Some(tag);
                        state.shape_revision += 1;
                        let filtered_rows = crate::sidebar::rows(state, cx.model);
                        if !state
                            .cursor
                            .is_some_and(|cursor| filtered_rows.contains(&cursor))
                        {
                            state.cursor = filtered_rows.first().copied();
                        }
                    } else {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Warning,
                            text: "Enter a valid tag to filter by.".into(),
                        })];
                    }
                }
                None => {
                    let tags = cx.model.all_tags();
                    if tags.is_empty() && state.tag_filter.is_none() {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "No session tags yet. Use /tag to add one.".into(),
                        })];
                    }
                    let mut items = Vec::new();
                    if state.tag_filter.is_some() {
                        items.push(picker::Item::new("", "All chats").detail("clear tag filter"));
                    }
                    for (tag, count) in tags {
                        let noun = if count == 1 { "session" } else { "sessions" };
                        items.push(
                            picker::Item::new(tag.clone(), format!("#{tag}"))
                                .detail(format!("{count} {noun}")),
                        );
                    }
                    return vec![Action::OpenPicker(picker::Spec {
                        title: "Filter chats by tag".into(),
                        kind: picker::Kind::Search {
                            items: items.into_iter().collect(),
                            initial: String::new(),
                        },
                        purpose: picker::Purpose::FilterTag,
                    })];
                }
            },
            "sidebar.filterGroup" => match command.arg.as_deref() {
                Some(arg) => {
                    let trimmed = arg.trim();
                    let existing = normalize_group_name(trimmed).and_then(|group| {
                        cx.model.all_groups().into_iter().find_map(|(existing, _)| {
                            (group_case(&existing) == group_case(&group)).then_some(existing)
                        })
                    });
                    if let Some(group) = existing {
                        state.group_filter = Some(group);
                        state.shape_revision += 1;
                        let filtered_rows = crate::sidebar::rows(state, cx.model);
                        if !state
                            .cursor
                            .is_some_and(|cursor| filtered_rows.contains(&cursor))
                        {
                            state.cursor = filtered_rows.first().copied();
                        }
                    } else if trimmed.is_empty()
                        || trimmed.eq_ignore_ascii_case("all")
                        || trimmed.eq_ignore_ascii_case("clear")
                    {
                        if state.group_filter.take().is_some() {
                            state.shape_revision += 1;
                        }
                    } else if let Some(group) = normalize_group_name(trimmed) {
                        state.group_filter = Some(group);
                        state.shape_revision += 1;
                        let filtered_rows = crate::sidebar::rows(state, cx.model);
                        if !state
                            .cursor
                            .is_some_and(|cursor| filtered_rows.contains(&cursor))
                        {
                            state.cursor = filtered_rows.first().copied();
                        }
                    } else {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Warning,
                            text: "Enter a valid group to filter by.".into(),
                        })];
                    }
                }
                None => {
                    let groups = cx.model.all_groups();
                    if groups.is_empty() && state.group_filter.is_none() {
                        return vec![Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "No session groups yet. Use /session-group to assign one.".into(),
                        })];
                    }
                    let mut items = Vec::new();
                    if state.group_filter.is_some() {
                        items.push(picker::Item::new("", "All chats").detail("clear group filter"));
                    }
                    for (group, count) in groups {
                        let noun = if count == 1 { "chat" } else { "chats" };
                        items.push(
                            picker::Item::new(group.clone(), group)
                                .detail(format!("{count} {noun}")),
                        );
                    }
                    return vec![Action::OpenPicker(picker::Spec {
                        title: "Filter chats by group".into(),
                        kind: picker::Kind::Search {
                            items: items.into_iter().collect(),
                            initial: String::new(),
                        },
                        purpose: picker::Purpose::FilterGroup,
                    })];
                }
            },
            "sidebar.clearFilter" => {
                if state.tag_filter.take().is_some() | state.group_filter.take().is_some() {
                    state.shape_revision += 1;
                }
                return set_filter(state, "");
            }
            "sidebar.snoozeGroup" | "sidebar.wakeGroup" => {
                let group = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.strip_prefix("group:")?.parse::<u64>().ok())
                    .or_else(|| {
                        state.by_group.then(|| match rows.get(selected)? {
                            Row::Group(group) | Row::MoreGroup(group) => Some(*group),
                            _ => None,
                        })?
                    });
                if let Some(group) = group.filter(|group| *group != 0) {
                    let command = if command.id == "sidebar.snoozeGroup" {
                        "session.snoozeGroup"
                    } else {
                        "session.wakeGroup"
                    };
                    return vec![Action::Command(Command::with_arg(
                        command,
                        format!("group:{group}"),
                    ))];
                }
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Select a custom group heading first.".into(),
                })];
            }
            "sidebar.pinGroup" => {
                let group = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.strip_prefix("group:")?.parse::<u64>().ok())
                    .or_else(|| {
                        (state.open && state.by_group).then(|| match rows.get(selected)? {
                            Row::Group(group) | Row::MoreGroup(group) => Some(*group),
                            _ => None,
                        })?
                    });
                if let Some(group) = group.filter(|group| *group != 0) {
                    let pinned = !state.pinned_groups.remove(&group);
                    if pinned {
                        state.pinned_groups.insert(group);
                    }
                    state.shape_revision += 1;
                    state.cursor = Some(Row::Group(group));
                    let name = cx
                        .model
                        .sessions()
                        .find_map(|session| {
                            cx.model
                                .session_group(session.id)
                                .filter(|name| session_group_key(name) == group)
                        })
                        .unwrap_or("custom group");
                    let state_word = if pinned { "Pinned" } else { "Unpinned" };
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        Action::Notify(Notice {
                            level: NoticeLevel::Success,
                            text: format!("{state_word} group {name}. Ctrl+Z undoes this."),
                        }),
                        crate::app::Action::RecordUndo {
                            label: format!(
                                "{} of group {name}",
                                if pinned { "pin" } else { "unpin" }
                            ),
                            ops: vec![crate::app::UndoOp::SetGroupPinned {
                                group,
                                pinned: !pinned,
                            }],
                        },
                    ];
                }
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Select a custom group heading to pin.".into(),
                })];
            }
            "sidebar.pin" => {
                let session = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or(cx.model.active);
                if let Some(session) = session.filter(|&id| cx.model.session(id).is_some()) {
                    let was_pinned = state.pinned.contains(&session);
                    if !state.pinned.remove(&session) {
                        state.pinned.insert(session);
                    }
                    state.shape_revision += 1;
                    state.cursor =
                        if crate::sidebar::rows(state, cx.model).contains(&Row::Session(session)) {
                            Some(Row::Session(session))
                        } else {
                            cx.model
                                .session(session)
                                .map(|meta| Row::Project(meta.project))
                        };
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        Action::Notify(hl_core::Notice {
                            level: hl_core::NoticeLevel::Success,
                            text: format!(
                                "{} chat. Ctrl+Z undoes this.",
                                if was_pinned { "Unpinned" } else { "Pinned" }
                            ),
                        }),
                        crate::app::Action::RecordUndo {
                            label: if was_pinned {
                                "unpin".into()
                            } else {
                                "pin".into()
                            },
                            ops: vec![crate::app::UndoOp::SetPinned {
                                session,
                                pinned: was_pinned,
                            }],
                        },
                    ];
                }
            }
            "sidebar.expand" | "sidebar.more" => {
                let group = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.strip_prefix("group:")?.parse::<u64>().ok())
                    .or_else(|| match rows.get(selected)? {
                        Row::Group(group) | Row::MoreGroup(group) => Some(*group),
                        Row::Session(session) => cx
                            .model
                            .session_group(*session)
                            .map(session_group_key)
                            .or(Some(0)),
                        _ => None,
                    });
                if state.by_group {
                    if let Some(group) = group {
                        if command.id == "sidebar.more" {
                            state.expanded_groups.insert(group);
                            state.shape_revision += 1;
                            if state.cursor == Some(Row::MoreGroup(group)) {
                                let mut sessions: Vec<_> = cx
                                    .model
                                    .sessions()
                                    .filter(|meta| !meta.archived)
                                    .filter(|meta| {
                                        cx.model
                                            .session_group(meta.id)
                                            .map(session_group_key)
                                            .unwrap_or(0)
                                            == group
                                    })
                                    .collect();
                                sessions
                                    .sort_by_key(|session| std::cmp::Reverse(session.updated_at));
                                let sessions = pinned_first(state, sessions);
                                let pinned = sessions
                                    .iter()
                                    .take_while(|session| state.pinned.contains(&session.id))
                                    .count();
                                let initial = pinned.max(INITIAL_SESSIONS);
                                if let Some(session) = sessions.get(initial) {
                                    state.cursor = Some(Row::Session(session.id));
                                }
                            }
                        } else {
                            state.cursor = Some(Row::Group(group));
                            if state.filter.is_empty() {
                                if !state.collapsed_groups.remove(&group) {
                                    state.collapsed_groups.insert(group);
                                }
                                state.shape_revision += 1;
                                return vec![Action::Effect(Effect::SavePrefs)];
                            }
                        }
                    }
                } else {
                    let project = command
                        .arg
                        .as_deref()
                        .and_then(|arg| arg.parse().ok())
                        .or_else(|| match rows.get(selected)? {
                            Row::Account(_) | Row::Group(_) | Row::MoreGroup(_) => None,
                            Row::Project(project) | Row::More(project) => Some(*project),
                            Row::Session(session) => {
                                cx.model.session(*session).map(|meta| meta.project)
                            }
                        });
                    if let Some(project) =
                        project.filter(|&id| !state.by_account && cx.model.project(id).is_some())
                    {
                        if command.id == "sidebar.more" {
                            state.expanded.insert(project);
                            state.shape_revision += 1;
                            if state.cursor == Some(Row::More(project))
                                && let Some(session) =
                                    cx.model.sessions_of(project).get(INITIAL_SESSIONS)
                            {
                                state.cursor = Some(Row::Session(session.id));
                            }
                        } else {
                            state.cursor = Some(Row::Project(project));
                            if state.filter.is_empty() {
                                if !state.collapsed.remove(&project) {
                                    state.collapsed.insert(project);
                                }
                                state.shape_revision += 1;
                                return vec![Action::Effect(Effect::SavePrefs)];
                            }
                        }
                    }
                }
            }
            "sidebar.filter" => {
                if let Some(query) = command.arg.as_deref() {
                    return set_filter(state, query);
                }
                return vec![Action::OpenPicker(Spec {
                    title: "Filter chats".into(),
                    kind: Kind::Input {
                        initial: state.filter.clone(),
                    },
                    purpose: Purpose::Module {
                        owner: "sidebar",
                        tag: "filter".into(),
                    },
                })];
            }
            "sidebar.archiveRead" => return confirm_archive_read(state, cx),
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
        Msg::Picked { tag, value } => {
            if tag == "filter" {
                return set_filter(state, &value);
            }
            if tag == ARCHIVE_READ && value != "cancel" {
                return archive_read(state, cx, &value);
            }
        }
        Msg::Reveal(session) => {
            let row = Row::Session(session);
            state.cursor = rows.contains(&row).then_some(row).or_else(|| {
                if state.by_group {
                    return Some(Row::Group(
                        cx.model
                            .session_group(session)
                            .map(session_group_key)
                            .unwrap_or(0),
                    ));
                }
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
                if state.by_group {
                    let group = match rows.get(selected) {
                        Some(Row::Group(group) | Row::MoreGroup(group)) => Some(*group),
                        Some(Row::Session(session)) => Some(
                            cx.model
                                .session_group(*session)
                                .map(session_group_key)
                                .unwrap_or(0),
                        ),
                        _ => None,
                    };
                    if let Some(group) = group {
                        let collapsed = state.collapsed_groups.contains(&group);
                        if collapsed == (key.code == KeyCode::Right) {
                            return vec![cmd("sidebar.expand", format!("group:{group}"))];
                        }
                        state.cursor = Some(Row::Group(group));
                    }
                } else if state.by_account {
                    if key.code == KeyCode::Left
                        && let Some(Row::Session(session)) = rows.get(selected)
                    {
                        state.cursor = cx
                            .model
                            .session(*session)
                            .map(|meta| Row::Account(meta.account));
                    }
                } else {
                    let project = match rows.get(selected) {
                        Some(Row::Project(project) | Row::More(project)) => Some(*project),
                        Some(Row::Session(session)) => {
                            cx.model.session(*session).map(|m| m.project)
                        }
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
            let Areas {
                title,
                filter,
                tree,
                usage,
                links,
                ..
            } = areas(
                area,
                cx.model.usage_accounts().count(),
                has_sidebar_filter(state),
            );
            let click = mouse.kind == MouseEventKind::Down(MouseButton::Left);
            if click && ui::contains(new_button(title), mouse.column, mouse.row) {
                return vec![Action::Command(Command::new("session.new"))];
            }
            if click && ui::contains(collapse_button(title), mouse.column, mouse.row) {
                return vec![Action::Command(Command::new("sidebar.toggle"))];
            }
            if click && !filter.is_empty() && ui::contains(filter, mouse.column, mouse.row) {
                return vec![Action::Command(Command::new("sidebar.clearFilter"))];
            }
            if click && ui::contains(links, mouse.column, mouse.row) {
                let (_, id, arg) = LINKS[usize::from(mouse.row - links.y)];
                return vec![Action::Command(match arg {
                    Some(arg) => Command::with_arg(id, arg),
                    None => Command::new(id),
                })];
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
                    (
                        MouseEventKind::Down(MouseButton::Left),
                        Some(row @ Row::Project(project)),
                    ) if mouse.column + 1 >= plus_column(tree) => {
                        state.cursor = Some(row);
                        return vec![cmd("session.new", project)];
                    }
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
    let Areas {
        title,
        filter,
        tree,
        usage,
        links,
        rules,
    } = areas(
        area,
        cx.model.usage_accounts().count(),
        has_sidebar_filter(state),
    );
    for rule in rules.into_iter().filter(|rule| rule.width > 2) {
        for y in rule.y..rule.bottom() {
            buf.set_stringn(
                rule.x + 1,
                y,
                "─".repeat(usize::from(rule.width - 2)),
                usize::from(rule.width - 2),
                theme.fg(Role::Border),
            );
        }
    }
    if !title.is_empty() {
        let heading = if focused_pane {
            theme.fg(Role::Accent).add_modifier(Modifier::BOLD)
        } else {
            theme.fg(Role::TextMuted)
        };
        let label = if state.by_group {
            " Groups".to_owned()
        } else if state.by_account {
            " Accounts".to_owned()
        } else {
            " Chats".to_owned()
        };
        let label = if state.filter.is_empty() {
            label
        } else {
            format!("{label} /{}", state.filter)
        };
        buf.set_stringn(title.x, title.y, label, usize::from(title.width), heading);
        for (button, label) in [
            (new_button(title), NEW_BUTTON),
            (collapse_button(title), COLLAPSE_BUTTON),
        ] {
            if button.x > title.x + 10 {
                buf.set_stringn(
                    button.x,
                    button.y,
                    format!(" {label} "),
                    usize::from(button.width),
                    theme.fg(Role::TextMuted),
                );
            }
        }
    }
    for (y, (label, _, _)) in (links.y..links.bottom()).zip(LINKS) {
        buf.set_stringn(
            links.x,
            y,
            format!(" {label}"),
            usize::from(links.width),
            theme.fg(Role::TextMuted),
        );
    }
    if has_sidebar_filter(state) && !filter.is_empty() {
        let mut labels = Vec::new();
        if let Some(tag) = state.tag_filter.as_deref() {
            labels.push(format!("#{tag}"));
        }
        if let Some(group) = state.group_filter.as_deref() {
            labels.push(format!("group:{group}"));
        }
        buf.set_stringn(
            filter.x,
            filter.y,
            format!(" {}", labels.join(" ")),
            usize::from(filter.width.saturating_sub(2)),
            theme.fg(Role::Accent),
        );
        if filter.width >= 4 {
            buf.set_stringn(
                filter.right() - 2,
                filter.y,
                "×",
                1,
                theme.fg(Role::TextMuted),
            );
        }
    }
    let area = content(area);
    let rows = rows(state, cx.model);
    if rows.is_empty() && has_sidebar_filter(state) && !tree.is_empty() {
        buf.set_stringn(
            tree.x,
            tree.y,
            " No matching chats",
            usize::from(tree.width),
            theme.fg(Role::TextMuted),
        );
    }
    let selected = cursor(state, cx.model, &rows);
    let first = first_visible(selected, tree.height);
    let width = usize::from(area.width);
    if rows.is_empty() && !state.filter.is_empty() && !tree.is_empty() {
        buf.set_stringn(
            tree.x + 1,
            tree.y,
            "No chats match",
            width.saturating_sub(1),
            theme.fg(Role::TextMuted),
        );
    }
    for (y, (index, row)) in
        (tree.y..tree.bottom()).zip(rows.iter().copied().enumerate().skip(first))
    {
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
                    let caret = if state.filter.is_empty() && state.collapsed.contains(&project.id)
                    {
                        '▸'
                    } else {
                        '▾'
                    };
                    buf.set_stringn(
                        area.x,
                        y,
                        format!(" {caret}"),
                        width,
                        style.fg(theme.color(Role::TextFaint)),
                    );
                    buf.set_stringn(
                        area.x + 3,
                        y,
                        &project.name,
                        width.saturating_sub(6),
                        style.fg(theme.color(Role::SidebarHeading)),
                    );
                    if tree.width > 12 {
                        buf.set_stringn(
                            plus_column(tree),
                            y,
                            "+",
                            1,
                            style.fg(theme.color(Role::TextFaint)),
                        );
                    }
                }
            }
            Row::Group(group) => {
                let name = if group == 0 {
                    "Ungrouped"
                } else {
                    cx.model.group_name(group).unwrap_or("Group")
                };
                let caret = if state.filter.is_empty() && state.collapsed_groups.contains(&group) {
                    '▸'
                } else {
                    '▾'
                };
                buf.set_stringn(
                    area.x,
                    y,
                    format!(" {caret}"),
                    width,
                    style.fg(theme.color(Role::TextFaint)),
                );
                buf.set_stringn(
                    area.x + 3,
                    y,
                    name,
                    width.saturating_sub(6),
                    style.fg(theme.color(Role::SidebarHeading)),
                );
                if group != 0 && state.pinned_groups.contains(&group) && area.width > 8 {
                    buf.set_stringn(
                        area.right() - 2,
                        y,
                        "*",
                        1,
                        style.fg(theme.color(Role::Accent)),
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
                    StatusMark::Unread => ('●', Role::StatusUnread),
                };
                buf.set_stringn(
                    area.x + 2,
                    y,
                    mark.to_string(),
                    1,
                    style.fg(theme.color(role)),
                );
                let title = if focused || active {
                    style
                } else {
                    style.fg(theme.color(Role::TextMuted))
                };
                let title_budget = width.saturating_sub(14);
                let tags = cx.model.session_tags(session.id);
                let mut badges = Vec::new();
                if !state.by_group
                    && let Some(group) = cx.model.session_group(session.id)
                {
                    badges.push(format!("▣{group}"));
                }
                if !tags.is_empty() {
                    badges.push(if tags.len() == 1 {
                        format!("#{}", tags[0])
                    } else {
                        format!("#{} +{}", tags[0], tags.len() - 1)
                    });
                }
                let metadata = badges.join(" ");
                if metadata.is_empty() || title_budget < 8 {
                    buf.set_stringn(area.x + 4, y, &session.title, title_budget, title);
                } else {
                    let badge_w = metadata.width().min(title_budget / 2);
                    let max_title = title_budget.saturating_sub(badge_w + 1);
                    let (next_x, _) =
                        buf.set_stringn(area.x + 4, y, &session.title, max_title, title);
                    let remaining =
                        (area.x + 4 + title_budget as u16).saturating_sub(next_x + 1) as usize;
                    if remaining > 0 {
                        buf.set_stringn(
                            next_x + 1,
                            y,
                            &metadata,
                            remaining,
                            style.fg(theme.color(Role::Accent)),
                        );
                    }
                }
                let badge = cx
                    .model
                    .account(session.account)
                    .map(|account| account.badge())
                    .unwrap_or_default();
                if area.width > 18
                    && let Some(passed) = cx
                        .model
                        .transcripts
                        .get(&session.id)
                        .and_then(|transcript| transcript.latest_verification_status())
                {
                    let (mark, role) = if passed {
                        ('✓', Role::Success)
                    } else {
                        ('×', Role::Error)
                    };
                    buf.set_stringn(
                        area.right() - 11,
                        y,
                        mark.to_string(),
                        1,
                        style.fg(theme.color(role)),
                    );
                }
                if state.pinned.contains(&session.id) && area.width > 12 {
                    buf.set_stringn(
                        area.right() - 10,
                        y,
                        "*",
                        1,
                        style.fg(theme.color(Role::Accent)),
                    );
                }
                buf.set_stringn(
                    area.right() - 9,
                    y,
                    badge,
                    2,
                    style.fg(theme.color(Role::TextFaint)),
                );
                buf.set_stringn(
                    area.right() - 5,
                    y,
                    format!("{:>4}", ui::age(cx.model.now, session.updated_at)),
                    4,
                    style.fg(theme.color(Role::TextFaint)),
                );
            }
            Row::More(_) | Row::MoreGroup(_) => {
                buf.set_stringn(
                    area.x + 4,
                    y,
                    "Show more",
                    width.saturating_sub(4),
                    style.fg(theme.color(Role::TextFaint)),
                );
            }
        }
    }
    view_usage(state, cx, usage, buf);
}

fn view_usage(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if area.is_empty() {
        return;
    }
    let theme = cx.theme;
    let width = usize::from(area.width);
    buf.set_stringn(area.x, area.y, " Usage", width, theme.fg(Role::TextMuted));
    let week: u64 = cx.model.spend.values().map(|spend| spend.week).sum();
    if week > 0 {
        let total = format!("{} this week", ui::tokens(week));
        let total_width = total.chars().count() as u16;
        if area.width > total_width + 8 {
            buf.set_stringn(
                area.right() - total_width,
                area.y,
                total,
                usize::from(total_width),
                theme.fg(Role::TextFaint),
            );
        }
    }
    let mut accounts: Vec<_> = cx.model.usage_accounts().collect();
    let peak = |id| {
        cx.model.usage.get(&id).and_then(|usage| {
            usage
                .windows()
                .iter()
                .max_by(|left, right| left.used_pct.total_cmp(&right.used_pct))
        })
    };
    let pct = |id| peak(id).map_or(-1.0, |window| window.used_pct);
    let live = accounts
        .iter()
        .any(|account| AccountSlot::for_id(account.id).is_some());
    if !live {
        accounts.sort_by(|left, right| pct(right.id).total_cmp(&pct(left.id)));
    }
    let offset = state.usage_offset.min(
        accounts
            .len()
            .saturating_sub(usize::from(area.height.saturating_sub(1))),
    );
    const METER: u16 = 14;
    let name_width = usize::from(area.width.saturating_sub(METER + 2)).min(width);
    for (y, account) in (area.y + 1..area.bottom()).zip(accounts.into_iter().skip(offset)) {
        let (label_end, _) = buf.set_stringn(
            area.x,
            y,
            format!(" {}", account.display_name()),
            name_width,
            theme.fg(Role::TextMuted),
        );
        match peak(account.id) {
            Some(window) if area.width > METER + 6 => {
                let stale = live
                    && matches!(
                        cx.model.usage.get(&account.id),
                        Some(UsageState::Stale { .. })
                    );
                let [filled, track] = ui::meter(window.used_pct, 5, theme);
                let reset = ui::reset_at(cx.model.now, window)
                    .map(|at| ui::until_short(cx.model.now, at))
                    .unwrap_or_default();
                let line = Line::from(vec![
                    filled,
                    track,
                    Span::styled(
                        format!(
                            " {:>4}",
                            format!("{}{:.0}%", if stale { "~" } else { "" }, window.used_pct)
                        ),
                        theme.fg(ui::usage_role(window.used_pct)),
                    ),
                    Span::styled(format!(" {reset:>3}"), theme.fg(Role::TextFaint)),
                ]);
                buf.set_line(area.right() - METER, y, &line, METER);
            }
            Some(_) => {}
            None => {
                let summary = cx.model.usage_summary(account.id);
                let room = area.right().saturating_sub(label_end + 1);
                let width = (summary.chars().count() as u16).min(room);
                buf.set_stringn(
                    area.right() - width,
                    y,
                    summary,
                    usize::from(width),
                    theme.fg(Role::TextFaint),
                );
            }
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
    use super::{INITIAL_SESSIONS, Row, menu_items, rows, sessions_in_order};
    use crate::app::{Action, Effect, update};
    use crate::commands::Command;
    use crate::testing::{booted, press, render, type_text};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

    #[test]
    fn verification_results_show_a_session_badge() {
        let mut state = booted(120, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        let title = state.model.session(session).unwrap().title.clone();
        let row = |state: &_| {
            render(state)
                .lines()
                .find(|line| line.starts_with("    ") && line.trim_start().starts_with(&title))
                .unwrap_or_default()
                .to_owned()
        };
        assert!(!row(&state).contains('✓'));
        crate::app::update(
            &mut state,
            Action::ShellCompleted {
                session,
                command: "cargo test --workspace".into(),
                output: "ok".into(),
                exit_code: Some(0),
                local_only: false,
                verification: true,
            },
        );
        assert!(row(&state).contains('✓'));
    }

    #[test]
    fn sidebar_rows_refresh_after_session_upserts() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let _ = render(&state);
        let session = state.model.sessions().next().unwrap().id;
        let mut renamed = state.model.session(session).unwrap().clone();
        renamed.title = "sideprobe".into();
        renamed.updated_at = chrono::Utc::now();
        renamed.archived = false;
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(renamed));

        assert!(render(&state).contains("sideprobe"));
    }

    #[test]
    fn sidebar_filter_narrows_chats_and_can_be_edited_or_cleared() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        assert!(render(&state).contains("pricing-table"));
        assert!(render(&state).contains("deploy-preview"));

        type_text(&mut state, "/filter pricing");
        press(&mut state, "enter");
        assert!(render(&state).contains("pricing-table"));
        assert!(!render(&state).contains("deploy-preview"));
        assert!(render(&state).contains("Chats /pricing"));

        type_text(&mut state, "/filter");
        press(&mut state, "enter");
        press(&mut state, "ctrl+u");
        type_text(&mut state, "tui");
        press(&mut state, "enter");
        assert!(render(&state).contains("tui-plan"));
        assert!(!render(&state).contains("pricing-table"));

        type_text(&mut state, "/filter no-such-chat");
        press(&mut state, "enter");
        assert!(render(&state).contains("No chats match"));

        type_text(&mut state, "/clear-filter");
        press(&mut state, "enter");
        assert!(render(&state).contains("pricing-table"));
        assert!(render(&state).contains("deploy-preview"));
    }

    #[test]
    fn sidebar_filter_matches_greek_sigma_caselessly() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.sessions().next().unwrap().id;
        let mut renamed = state.model.session(session).unwrap().clone();
        renamed.title = "ΚΟΣΜΟΣ".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(renamed));

        type_text(&mut state, "/filter ΚΟΣ");
        press(&mut state, "enter");

        assert!(render(&state).contains("ΚΟΣΜΟΣ"));
    }

    #[test]
    fn expanding_a_filtered_project_does_not_change_hidden_collapse_state() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state
            .model
            .sessions()
            .find(|session| session.title == "pricing-table")
            .unwrap();
        let project = session.project.to_string();
        assert!(render(&state).contains("pricing-table"));

        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "sidebar.expand",
                project.clone(),
            )),
        );
        assert!(!render(&state).contains("pricing-table"));

        type_text(&mut state, "/filter pricing");
        press(&mut state, "enter");
        assert!(render(&state).contains("pricing-table"));
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "sidebar.expand",
                project,
            )),
        );

        type_text(&mut state, "/clear-filter");
        press(&mut state, "enter");
        assert!(!render(&state).contains("pricing-table"));
    }

    #[test]
    fn left_on_a_filtered_chat_selects_its_parent_project() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        type_text(&mut state, "/filter pricing");
        press(&mut state, "enter");
        state.focus = crate::app::Focus::Sidebar;
        let chat = rows(&state.sidebar, &state.model)
            .iter()
            .position(|row| matches!(row, Row::Session(_)))
            .expect("a filtered chat row");
        state.sidebar.cursor = rows(&state.sidebar, &state.model).get(chat).copied();

        update(
            &mut state,
            Action::Sidebar(super::Msg::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE,
            ))),
        );

        assert!(matches!(state.sidebar.cursor, Some(Row::Project(_))));
    }

    #[test]
    fn left_on_a_filtered_account_grouped_chat_selects_its_account() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        type_text(&mut state, "/filter pricing");
        press(&mut state, "enter");
        state.focus = crate::app::Focus::Sidebar;
        let rows = rows(&state.sidebar, &state.model);
        let chat = rows
            .iter()
            .position(|row| matches!(row, Row::Session(_)))
            .expect("a filtered chat row");
        let session = match rows[chat] {
            Row::Session(session) => session,
            _ => unreachable!(),
        };
        let account = state.model.session(session).unwrap().account;
        state.sidebar.cursor = rows.get(chat).copied();
        drop(rows);

        update(
            &mut state,
            Action::Sidebar(super::Msg::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE,
            ))),
        );

        assert_eq!(state.sidebar.cursor, Some(Row::Account(account)));
    }

    #[test]
    fn an_upserted_session_moves_its_project_and_row_to_the_top() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let _ = render(&state);
        let order = sessions_in_order(&state.sidebar, &state.model);
        let last = *order.last().unwrap();
        let mut bumped = state.model.session(last).unwrap().clone();
        bumped.updated_at = state.model.now + chrono::Duration::minutes(1);
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(bumped.clone()));

        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(
            &visible[..2],
            &[Row::Project(bumped.project), Row::Session(last)]
        );
        assert_eq!(sessions_in_order(&state.sidebar, &state.model)[0], last);
    }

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
        let line = |state: &_, row| render(state).lines().nth(row).unwrap().to_owned();
        assert!(line(&state, 0).starts_with(" Chats"));
        assert_eq!(
            update(&mut state, mouse(MouseButton::Left, 2)),
            vec![Effect::SavePrefs]
        );
        assert!(line(&state, 2).starts_with(" ▸ hyperlattice"));
        assert!(!render(&state).contains("tui-plan"));
        assert_eq!(state.prefs().collapsed_projects.len(), 1);
        update(&mut state, mouse(MouseButton::Left, 2));
        update(&mut state, mouse(MouseButton::Right, 3));
        assert!(render(&state).contains("Copy path"));
        for _ in 0..5 {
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

    #[test]
    fn group_filter_accepts_a_group_named_all() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        assert!(state.model.set_session_group(session, "All"));

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.filterGroup", "all")),
        );

        assert_eq!(state.sidebar.group_filter.as_deref(), Some("All"));
        assert!(render(&state).contains("group:All"));
    }

    #[test]
    fn collapsed_groups_are_saved_to_preferences() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        assert!(state.model.set_session_group(session, "Release"));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let key = crate::model::session_group_key("Release");

        let effects = update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.expand", format!("group:{key}"))),
        );

        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert!(state.sidebar.collapsed_groups.contains(&key));
        assert!(state.prefs().collapsed_groups.contains(&key));
    }

    #[test]
    fn the_sidebar_filter_matches_without_requiring_accents() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        state
            .model
            .sessions
            .iter_mut()
            .find(|meta| meta.id == session)
            .unwrap()
            .title = "Précision review".into();
        state.sidebar.filter = "precision".into();
        assert!(rows(&state.sidebar, &state.model).contains(&Row::Session(session)));
        state.sidebar.filter = "précision".into();
        assert!(rows(&state.sidebar, &state.model).contains(&Row::Session(session)));
    }

    #[test]
    fn pinned_groups_move_first_and_stay_in_preferences() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let sessions: Vec<_> = state.model.sessions().map(|session| session.id).collect();
        assert!(state.model.set_session_group(sessions[0], "Alpha"));
        assert!(state.model.set_session_group(sessions[1], "Zulu"));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let alpha = crate::model::session_group_key("Alpha");
        let zulu = crate::model::session_group_key("Zulu");
        assert_eq!(rows(&state.sidebar, &state.model)[0], Row::Group(alpha));

        let effects = update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.pinGroup",
                format!("group:{zulu}"),
            )),
        );

        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert_eq!(rows(&state.sidebar, &state.model)[0], Row::Group(zulu));
        assert!(state.prefs().pinned_groups.contains(&zulu));
        assert!(
            render(&state)
                .lines()
                .any(|line| line.contains("Zulu") && line.contains('*'))
        );

        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.pinGroup",
                format!("group:{zulu}"),
            )),
        );
        assert_eq!(rows(&state.sidebar, &state.model)[0], Row::Group(alpha));
        assert!(!state.prefs().pinned_groups.contains(&zulu));
    }

    #[test]
    fn the_session_context_menu_opens_snooze_choices() {
        use ratatui::crossterm::event::MouseButton;
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: 6,
                row: 3,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert!(render(&state).contains("Snooze or wake"));
        press(&mut state, "down");
        press(&mut state, "enter");
        assert!(render(&state).contains("In 1 hour"));
        assert!(render(&state).contains("Indefinitely"));
    }

    #[test]
    fn ungrouped_does_not_offer_group_pinning() {
        assert!(menu_items(Row::Group(0)).is_empty());
    }

    #[test]
    fn the_palette_pin_command_requires_a_visible_group_heading() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        assert!(state.model.set_session_group(session, "Release"));

        let effects = update(
            &mut state,
            Action::Command(Command::new("sidebar.pinGroup")),
        );
        assert!(effects.is_empty());
        assert!(state.prefs().pinned_groups.is_empty());

        update(&mut state, Action::Command(Command::new("sidebar.group")));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let key = crate::model::session_group_key("Release");
        state.sidebar.cursor = Some(Row::Group(key));
        let effects = update(
            &mut state,
            Action::Command(Command::new("sidebar.pinGroup")),
        );
        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert!(state.prefs().pinned_groups.contains(&key));

        // With the sidebar closed, the hidden cursor no longer drives the palette command.
        press(&mut state, "ctrl+b");
        assert!(!state.sidebar.open);
        let unpinned = update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.pinGroup",
                format!("group:{key}"),
            )),
        );
        assert_eq!(unpinned, vec![Effect::SavePrefs]);
        let effects = update(
            &mut state,
            Action::Command(Command::new("sidebar.pinGroup")),
        );
        assert!(effects.is_empty(), "a hidden cursor must not toggle pins");
        assert!(!state.prefs().pinned_groups.contains(&key));
    }

    #[test]
    fn the_group_context_menu_pins_a_group() {
        use ratatui::crossterm::event::MouseButton;
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        assert!(state.model.set_session_group(session, "Release"));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let key = crate::model::session_group_key("Release");

        update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: 6,
                row: 2,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert!(render(&state).contains("Pin or unpin group"));
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.prefs().pinned_groups.contains(&key));
    }

    #[test]
    fn show_more_in_group_mode_selects_the_first_newly_shown_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let mut grouped: Vec<_> = state
            .model
            .sessions()
            .take(INITIAL_SESSIONS + 1)
            .map(|session| (session.id, session.updated_at))
            .collect();
        for (session, _) in &grouped {
            assert!(state.model.set_session_group(*session, "Release"));
        }
        grouped.sort_by_key(|(_, updated_at)| std::cmp::Reverse(*updated_at));
        let first_new = grouped[INITIAL_SESSIONS].0;
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let key = crate::model::session_group_key("Release");
        let visible = rows(&state.sidebar, &state.model);
        assert!(visible.contains(&Row::MoreGroup(key)), "{visible:?}");
        state.sidebar.cursor = Some(Row::MoreGroup(key));
        drop(visible);

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.more", format!("group:{key}"))),
        );

        assert_eq!(state.sidebar.cursor, Some(Row::Session(first_new)));
        assert!(!rows(&state.sidebar, &state.model).contains(&Row::MoreGroup(key)));
    }

    #[test]
    fn pinned_chats_move_to_the_top_and_stay_in_preferences() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let active = state.model.active.unwrap();
        type_text(&mut state, "/pin");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.prefs().pinned_sessions.contains(&active));

        let pinned = state
            .model
            .sessions()
            .find(|session| session.title == "pricing-table")
            .unwrap()
            .id;
        let before = render(&state);
        let deploy_before = before
            .lines()
            .position(|line| line.contains("deploy-preview"));
        let pricing_before = before
            .lines()
            .position(|line| line.contains("pricing-table"));
        assert!(pricing_before > deploy_before);
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.pin", pinned.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        let after = render(&state);
        let deploy = after
            .lines()
            .position(|line| line.contains("deploy-preview"));
        let pricing = after
            .lines()
            .position(|line| line.contains("pricing-table"));
        assert!(pricing < deploy);
        assert!(
            after
                .lines()
                .any(|line| line.contains("pricing-table") && line.contains('*'))
        );

        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.pin", pinned.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        assert!(!state.prefs().pinned_sessions.contains(&pinned));
    }

    #[test]
    fn pinning_updates_numeric_session_shortcuts() {
        let mut state = booted(100, 30);
        let older = state
            .model
            .sessions()
            .find(|session| session.title == "tui-plan")
            .unwrap()
            .id;
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", older.to_string())),
        );
        press(&mut state, "alt+1");
        assert_eq!(state.model.active, Some(older));
    }

    #[test]
    fn every_pinned_chat_stays_before_show_more_and_unpinning_keeps_a_visible_cursor() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let pinned: Vec<_> = state
            .model
            .sessions_of(project)
            .into_iter()
            .take(INITIAL_SESSIONS + 1)
            .map(|session| session.id)
            .collect();
        assert_eq!(pinned.len(), INITIAL_SESSIONS + 1);
        for session in &pinned {
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.pin", session.to_string())),
            );
        }
        let visible = rows(&state.sidebar, &state.model);
        let more = visible
            .iter()
            .position(|row| matches!(row, Row::More(row_project) if *row_project == project))
            .unwrap();
        for session in &pinned {
            let position = visible
                .iter()
                .position(|row| *row == Row::Session(*session))
                .unwrap();
            assert!(position < more);
        }

        let hidden_after_unpin = pinned[INITIAL_SESSIONS];
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.pin",
                hidden_after_unpin.to_string(),
            )),
        );
        assert_eq!(state.sidebar.cursor, Some(Row::Project(project)));
    }

    #[test]
    fn account_grouping_keeps_saved_chats_from_signed_out_accounts_in_session_order() {
        let mut state = booted(100, 30);
        let saved = state
            .model
            .sessions()
            .find(|session| session.title == "deploy-preview")
            .unwrap()
            .id;
        let account = state.model.session(saved).unwrap().account;
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        state
            .model
            .usage
            .insert(account, hl_core::UsageState::SignedOut);
        assert!(sessions_in_order(&state.sidebar, &state.model).contains(&saved));
    }

    #[test]
    fn the_project_plus_and_the_settings_links_dispatch_their_commands() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let click = |state: &mut _, column, row| {
            update(
                state,
                Action::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
            );
        };
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let screen = render(&state);
        let plus = screen
            .lines()
            .nth(2)
            .unwrap()
            .chars()
            .position(|c| c == '+')
            .unwrap() as u16;
        click(&mut state, plus, 2);
        assert!(crate::picker::captures_input(&state.picker));
        press(&mut state, "esc");
        let screen = render(&state);
        let row = screen
            .lines()
            .position(|line| line.contains("≡ Settings"))
            .unwrap() as u16;
        assert!(!screen.contains("Keybindings"));
        click(&mut state, 4, row);
        assert!(crate::settings::captures_input(&state.settings));
    }

    #[test]
    fn the_collapse_button_hides_the_sidebar() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let title = render(&state).lines().next().unwrap().to_owned();
        let column = title.chars().position(|c| c == '«').unwrap() as u16;
        let effects = update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert!(state.layout.sidebar.is_none());
        assert!(render(&state).starts_with(" ≡"));
    }

    #[test]
    fn a_rule_separates_the_chats_from_usage_and_the_links() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let screen = render(&state);
        let lines: Vec<&str> = screen.lines().collect();
        let usage = lines
            .iter()
            .position(|line| line.starts_with(" Usage"))
            .unwrap();
        let links = lines
            .iter()
            .position(|line| line.starts_with(" ≡ Settings"))
            .unwrap();
        for row in [usage - 1, links - 1] {
            let sidebar: String = lines[row].chars().take(31).collect();
            let sidebar = sidebar.trim_end();
            assert_eq!(sidebar, format!(" {}", "─".repeat(29)));
        }
        let click = |row: usize| {
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 4,
                row: row as u16,
                modifiers: KeyModifiers::NONE,
            })
        };
        assert_eq!(update(&mut state, click(usage - 1)), Vec::new());
        assert_eq!(update(&mut state, click(links - 1)), Vec::new());
        assert!(!crate::settings::captures_input(&state.settings));
        update(&mut state, click(usage));
        assert!(crate::settings::captures_input(&state.settings));
    }

    fn archived_by(effects: &[Effect]) -> std::collections::HashSet<hl_core::SessionId> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Engine(hl_core::EngineCommand::ArchiveSession { session }) => {
                    Some(*session)
                }
                _ => None,
            })
            .collect()
    }

    fn set_status(
        state: &mut crate::app::AppState,
        session: hl_core::SessionId,
        status: hl_core::SessionStatus,
    ) {
        state
            .model
            .apply(hl_core::EngineEvent::SessionStatus { session, status });
    }

    struct ArchiveReadSetup {
        state: crate::app::AppState,
        excluded: Vec<hl_core::SessionId>,
        candidates: std::collections::HashSet<hl_core::SessionId>,
    }

    fn archive_read_setup() -> ArchiveReadSetup {
        use hl_core::SessionStatus;
        let mut state = booted(120, 30);
        let active = state.model.active.unwrap();
        let all: Vec<_> = state.model.sessions().map(|meta| meta.id).collect();
        for &session in &all {
            set_status(&mut state, session, SessionStatus::Idle);
        }
        state.model.unread.clear();
        state.model.attention_pending.clear();
        let others: Vec<_> = sessions_in_order(&state.sidebar, &state.model)
            .iter()
            .copied()
            .filter(|&session| session != active)
            .collect();
        let [running, waiting, failed, unread, pinned, archived] = others[..6] else {
            panic!("the fixture has enough chats");
        };
        set_status(&mut state, running, SessionStatus::Running);
        set_status(&mut state, waiting, SessionStatus::WaitingPermission);
        set_status(&mut state, failed, SessionStatus::Failed);
        state.model.acknowledge_failure(failed);
        state.model.unread.insert(unread);
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", pinned.to_string())),
        );
        let mut meta = state.model.session(archived).unwrap().clone();
        meta.archived = true;
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(meta));
        let excluded = vec![active, running, waiting, failed, unread, pinned, archived];
        let candidates = all
            .into_iter()
            .filter(|session| !excluded.contains(session))
            .collect();
        ArchiveReadSetup {
            state,
            excluded,
            candidates,
        }
    }

    #[test]
    fn archive_read_confirms_then_archives_only_read_idle_chats() {
        let ArchiveReadSetup {
            mut state,
            excluded,
            candidates,
        } = archive_read_setup();
        assert!(!candidates.is_empty());
        type_text(&mut state, "/archive-read");
        let effects = press(&mut state, "enter");
        assert!(archived_by(&effects).is_empty());
        assert!(crate::picker::captures_input(&state.picker));
        assert!(render(&state).contains(&format!("Archive {} read idle chats?", candidates.len())));
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        let archived = archived_by(&effects);
        assert_eq!(archived, candidates);
        for session in excluded {
            assert!(!archived.contains(&session));
        }
    }

    #[test]
    fn cancelling_archive_read_archives_nothing() {
        let ArchiveReadSetup { mut state, .. } = archive_read_setup();
        update(
            &mut state,
            Action::Command(Command::new("sidebar.archiveRead")),
        );
        assert!(crate::picker::captures_input(&state.picker));
        let effects = press(&mut state, "enter");
        assert!(archived_by(&effects).is_empty());
        assert!(!crate::picker::captures_input(&state.picker));
    }

    #[test]
    fn archive_read_recomputes_candidates_when_confirmed() {
        let ArchiveReadSetup {
            mut state,
            mut candidates,
            ..
        } = archive_read_setup();
        update(
            &mut state,
            Action::Command(Command::new("sidebar.archiveRead")),
        );
        let mut changed = candidates.iter().copied().take(2);
        let became_unread = changed.next().unwrap();
        let became_running = changed.next().unwrap();
        state.model.unread.insert(became_unread);
        set_status(&mut state, became_running, hl_core::SessionStatus::Running);
        candidates.remove(&became_unread);
        candidates.remove(&became_running);
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        assert_eq!(archived_by(&effects), candidates);
    }

    #[test]
    fn archive_read_skips_chats_that_became_eligible_after_the_prompt() {
        let ArchiveReadSetup {
            mut state,
            candidates,
            ..
        } = archive_read_setup();
        let late = state
            .model
            .sessions()
            .map(|meta| meta.id)
            .find(|&session| state.model.status_of(session) == hl_core::SessionStatus::Running)
            .unwrap();
        update(
            &mut state,
            Action::Command(Command::new("sidebar.archiveRead")),
        );
        set_status(&mut state, late, hl_core::SessionStatus::Idle);
        state.model.unread.remove(&late);
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        assert_eq!(archived_by(&effects), candidates);
    }

    #[test]
    fn archive_read_with_no_candidates_only_reports_it() {
        let ArchiveReadSetup {
            mut state,
            candidates,
            ..
        } = archive_read_setup();
        for session in candidates {
            state.model.unread.insert(session);
        }
        let effects = update(
            &mut state,
            Action::Command(Command::new("sidebar.archiveRead")),
        );
        assert!(archived_by(&effects).is_empty());
        assert!(!crate::picker::captures_input(&state.picker));
        assert!(render(&state).contains("No read idle chats to archive."));
    }

    #[test]
    fn chats_archived_in_bulk_come_back_through_unarchive() {
        let ArchiveReadSetup {
            mut state,
            candidates,
            ..
        } = archive_read_setup();
        update(
            &mut state,
            Action::Command(Command::new("sidebar.archiveRead")),
        );
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        let restored = *archived_by(&effects).iter().next().unwrap();
        for session in candidates {
            let mut meta = state.model.session(session).unwrap().clone();
            meta.archived = true;
            state
                .model
                .apply(hl_core::EngineEvent::SessionUpserted(meta));
        }
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("session.unarchive", restored.to_string())),
            ),
            vec![Effect::Engine(hl_core::EngineCommand::UnarchiveSession {
                session: restored
            })]
        );
    }

    #[test]
    fn sidebar_displays_tags_and_filters_chats_by_tag() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(120, 30);
        press(&mut state, "ctrl+b");
        let target = state
            .model
            .sessions()
            .find(|session| session.title == "tui-plan")
            .unwrap()
            .id;
        assert!(state.model.add_tag(target, "urgent".into()));

        let screen = render(&state);
        assert!(screen.contains("#urgent"), "{screen}");

        type_text(&mut state, "/filter-tag urgent");
        press(&mut state, "enter");
        let filtered = render(&state);
        assert!(filtered.contains(" #urgent"), "{filtered}");
        assert!(filtered.contains("tui-plan"), "{filtered}");
        assert!(!filtered.contains("pricing-table"), "{filtered}");
        assert_eq!(
            sessions_in_order(&state.sidebar, &state.model).as_ref(),
            &vec![target]
        );

        let filter_row = filtered
            .lines()
            .position(|line| line.starts_with(" #urgent") && line.contains('×'))
            .unwrap() as u16;
        update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 4,
                row: filter_row,
                modifiers: KeyModifiers::NONE,
            }),
        );
        let cleared = render(&state);
        assert!(cleared.contains("pricing-table"), "{cleared}");
        assert!(sessions_in_order(&state.sidebar, &state.model).len() > 1);
    }
}

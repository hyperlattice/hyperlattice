use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::model::{Model, StatusMark, normalize_tag};
use crate::picker::{self, Kind, Purpose, Spec};
use crate::prefs::{Prefs, SnoozeAttention};
use crate::{theme::Role, ui};
use hl_core::{
    AccountSlot, EngineCommand, Notice, NoticeLevel, ProjectId, SessionId, SessionStatus,
    UsageState, display_session_title, fold_search_text,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const RECENT_CHATS_LIMIT: usize = 50;
const RECENT_FILTER_LIMIT: usize = 10;
const ARCHIVE_READ: &str = "archive-read";

#[derive(Clone, Debug)]
struct Snooze {
    until: Option<chrono::DateTime<chrono::Utc>>,
    attention: SnoozeAttention,
}

#[derive(Clone, Debug)]
pub struct State {
    open: bool,
    cursor: Option<Row>,
    history_scroll: usize,
    collapsed: HashSet<ProjectId>,
    pinned_projects: HashSet<ProjectId>,
    archived_projects: HashSet<ProjectId>,
    pinned: HashSet<SessionId>,
    snoozed: HashMap<SessionId, Snooze>,
    tag_filter: Option<String>,
    menu: Option<Menu>,
    usage_offset: usize,
    by_account: bool,
    filter: String,
    recent_chat_filters: Vec<String>,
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
            history_scroll: 0,
            collapsed: HashSet::new(),
            pinned_projects: HashSet::new(),
            archived_projects: HashSet::new(),
            pinned: HashSet::new(),
            snoozed: HashMap::new(),
            tag_filter: None,
            menu: None,
            usage_offset: 0,
            by_account: false,
            filter: String::new(),
            recent_chat_filters: Vec::new(),
            shape_revision: 0,
            rows_cache: RefCell::new(None),
            order_cache: RefCell::new(None),
            cursor_cache: RefCell::new(None),
        }
    }
}

#[derive(Clone, Debug)]
struct RowsCache {
    model_revision: (u64, u64, u64),
    shape_revision: u64,
    rows: Rc<Vec<Row>>,
}

#[derive(Clone, Debug)]
struct OrderCache {
    model_revision: (u64, u64, u64),
    shape_revision: u64,
    sessions: Rc<Vec<SessionId>>,
}

#[derive(Clone, Copy, Debug)]
struct CursorCache {
    model_revision: (u64, u64, u64),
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
enum Section {
    Working,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Section(Section),
    Session(SessionId),
}

#[derive(Clone, Copy, Debug)]
struct Menu {
    target: Row,
    selected: usize,
}

fn project_visible(state: &State, project: ProjectId) -> bool {
    !state.archived_projects.contains(&project)
}

pub(crate) fn project_archived(state: &State, project: ProjectId) -> bool {
    state.archived_projects.contains(&project)
}

pub(crate) fn shape_revision(state: &State) -> u64 {
    state.shape_revision
}

fn matches_filter(state: &State, model: &Model, session: SessionId) -> bool {
    state
        .tag_filter
        .as_deref()
        .is_none_or(|tag| model.has_tag(session, tag))
}

fn partitioned_sessions<'a>(
    state: &State,
    model: &'a Model,
    apply_tag_filter: bool,
) -> (Vec<&'a hl_core::SessionMeta>, Vec<&'a hl_core::SessionMeta>) {
    let mut history = Vec::new();
    let mut working = Vec::new();
    for session in model.sessions() {
        if session.archived
            || !project_visible(state, session.project)
            || state.snoozed.contains_key(&session.id)
            || (apply_tag_filter && !matches_filter(state, model, session.id))
        {
            continue;
        }
        if model.is_working_thread(session.id) {
            working.push(session);
        } else {
            history.push(session);
        }
    }
    history.sort_unstable_by(|a, b| {
        state
            .pinned
            .contains(&b.id)
            .cmp(&state.pinned.contains(&a.id))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    working.sort_unstable_by(|a, b| {
        state
            .pinned
            .contains(&b.id)
            .cmp(&state.pinned.contains(&a.id))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    (history, working)
}

pub fn all_sessions_in_order(state: &State, model: &Model) -> Vec<hl_core::SessionId> {
    let (history, working) = partitioned_sessions(state, model, false);
    history
        .into_iter()
        .chain(working)
        .map(|session| session.id)
        .collect()
}

pub fn sessions_in_order(state: &State, model: &Model) -> Rc<Vec<hl_core::SessionId>> {
    let model_revision = model.sidebar_revisions();
    if let Some(cache) = state.order_cache.borrow().as_ref()
        && cache.model_revision == model_revision
        && cache.shape_revision == state.shape_revision
    {
        return Rc::clone(&cache.sessions);
    }
    let ordered = Rc::new(uncached_sessions_in_order(state, model));
    *state.order_cache.borrow_mut() = Some(OrderCache {
        model_revision,
        shape_revision: state.shape_revision,
        sessions: Rc::clone(&ordered),
    });
    ordered
}

fn uncached_sessions_in_order(state: &State, model: &Model) -> Vec<hl_core::SessionId> {
    let (history, working) = partitioned_sessions(state, model, true);
    history
        .into_iter()
        .chain(working)
        .map(|session| session.id)
        .collect()
}

fn filter_case(value: &str) -> String {
    fold_search_text(value).replace('ς', "σ")
}

fn uncached_rows(state: &State, model: &Model) -> Vec<Row> {
    let query = filter_case(state.filter.trim());
    let text_filtering = !query.is_empty();
    let filtering = text_filtering || state.tag_filter.is_some();
    let device_folded = text_filtering.then(|| filter_case(model.device_name()));
    let matches_text = |session: &hl_core::SessionMeta| {
        if !text_filtering {
            return true;
        }
        let clean = display_session_title(&session.title, "Untitled chat");
        filter_case(&clean).contains(&query)
            || filter_case(&session.title).contains(&query)
            || model
                .project(session.project)
                .is_some_and(|project| filter_case(&project.name).contains(&query))
            || device_folded
                .as_deref()
                .is_some_and(|device| device.contains(&query))
            || model
                .account(session.account)
                .is_some_and(|account| filter_case(&account.display_name()).contains(&query))
    };

    let (mut history, mut working) = partitioned_sessions(state, model, true);
    if text_filtering {
        history.retain(|session| matches_text(session));
        working.retain(|session| matches_text(session));
    } else if !filtering {
        let pinned_history = history
            .iter()
            .take_while(|session| state.pinned.contains(&session.id))
            .count();
        let limit = pinned_history.max(RECENT_CHATS_LIMIT);
        history.truncate(limit);
    }

    let mut rows = Vec::with_capacity(history.len() + working.len() + 1);
    rows.extend(history.into_iter().map(|session| Row::Session(session.id)));
    if !working.is_empty() {
        rows.push(Row::Section(Section::Working));
        rows.extend(working.into_iter().map(|session| Row::Session(session.id)));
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

fn attention_snapshot(model: &Model, session: SessionId) -> SnoozeAttention {
    let transcript = model.transcripts.get(&session);
    SnoozeAttention {
        unread: model.unread.contains(&session),
        waiting: model.attention_pending.contains(&session)
            || model.status_of(session) == SessionStatus::WaitingPermission,
        failed: model.status_of(session) == SessionStatus::Failed,
        transcript_loaded: transcript.is_some(),
        transcript_items: transcript.map_or(0, |transcript| transcript.items.len()),
        errors: transcript.map_or(0, |transcript| {
            transcript
                .items
                .iter()
                .filter(|item| matches!(item, crate::transcript::Item::Error(_)))
                .count()
        }),
        permission: transcript
            .and_then(|transcript| transcript.pending_permission())
            .map(|prompt| prompt.id.to_string()),
        question: transcript
            .and_then(|transcript| transcript.pending_question())
            .map(|prompt| prompt.id.to_string()),
        plan: transcript
            .and_then(|transcript| transcript.pending_plan())
            .map(|prompt| prompt.proposal.id.to_string()),
    }
}

fn new_attention_evidence(before: &SnoozeAttention, current: &SnoozeAttention) -> bool {
    let transcript_evidence = before.transcript_loaded
        && (current.transcript_items > before.transcript_items
            || current.errors > before.errors
            || (current.permission != before.permission && current.permission.is_some())
            || (current.question != before.question && current.question.is_some())
            || (current.plan != before.plan && current.plan.is_some()));
    transcript_evidence
        || (!before.unread && current.unread)
        || (!before.waiting && current.waiting)
        || (!before.failed && current.failed)
}

pub fn snooze(
    state: &mut State,
    model: &Model,
    session: SessionId,
    until: Option<chrono::DateTime<chrono::Utc>>,
) {
    state.snoozed.insert(
        session,
        Snooze {
            until,
            attention: attention_snapshot(model, session),
        },
    );
    state.shape_revision += 1;
}

pub fn wake(state: &mut State, session: SessionId) -> bool {
    let woke = state.snoozed.remove(&session).is_some();
    if woke {
        state.shape_revision += 1;
    }
    woke
}

pub(crate) fn is_snoozed(state: &State, session: SessionId) -> bool {
    state.snoozed.contains_key(&session)
}

pub fn snoozed_sessions(state: &State) -> Vec<(SessionId, Option<chrono::DateTime<chrono::Utc>>)> {
    let mut sessions: Vec<_> = state
        .snoozed
        .iter()
        .map(|(id, snooze)| (*id, snooze.until))
        .collect();
    sessions.sort_unstable();
    sessions
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttentionEvent {
    Activity,
    Hydration,
    Status,
}

pub fn wake_for_attention_change(
    state: &mut State,
    model: &Model,
    session: SessionId,
    event: AttentionEvent,
) -> bool {
    let Some(snooze) = state.snoozed.get(&session) else {
        return false;
    };
    if model.session(session).is_none_or(|meta| meta.archived) {
        return false;
    }
    let evidence = match event {
        AttentionEvent::Activity => true,
        AttentionEvent::Hydration => {
            let current = attention_snapshot(model, session);
            new_attention_evidence(&snooze.attention, &current)
        }
        AttentionEvent::Status => {
            (!snooze.attention.waiting
                && (model.attention_pending.contains(&session)
                    || model.status_of(session) == SessionStatus::WaitingPermission))
                || (!snooze.attention.failed && model.status_of(session) == SessionStatus::Failed)
                || (!snooze.attention.unread && model.unread.contains(&session))
        }
    };
    if !evidence {
        return false;
    }
    state.snoozed.remove(&session);
    state.shape_revision += 1;
    true
}

pub(crate) struct WakeDue {
    pub woke: Vec<SessionId>,
    pub pruned: Vec<SessionId>,
}

impl WakeDue {
    pub(crate) fn changed(&self) -> bool {
        !self.woke.is_empty() || !self.pruned.is_empty()
    }
}

pub fn wake_due(state: &mut State, model: &Model) -> WakeDue {
    let mut result = WakeDue {
        woke: Vec::new(),
        pruned: Vec::new(),
    };
    if state.snoozed.is_empty() {
        return result;
    }
    let now = model.now;
    state.snoozed.retain(|session, snooze| {
        let Some(meta) = model.session(*session) else {
            if model.snapshot_loaded {
                result.pruned.push(*session);
                return false;
            }
            return true;
        };
        if meta.archived {
            result.pruned.push(*session);
            return false;
        }
        if snooze.until.is_some_and(|until| until <= now) {
            result.woke.push(*session);
            return false;
        }
        true
    });
    if result.changed() {
        state.shape_revision += 1;
    }
    result
}

pub(crate) fn earliest_snooze_deadline(state: &State) -> Option<chrono::DateTime<chrono::Utc>> {
    state
        .snoozed
        .values()
        .filter_map(|snooze| snooze.until)
        .min()
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("sidebar.toggle", "Sidebar: show or hide"),
        ("sidebar.expand", "Sidebar: expand or collapse a project"),
        ("sidebar.more", "Sidebar: show more sessions"),
        ("sidebar.pin", "Sidebar: pin or unpin the active chat"),
        (
            "sidebar.pinProject",
            "Sidebar: pin or unpin the selected project",
        ),
        (
            "sidebar.archiveProject",
            "Sidebar: archive or unarchive the selected project",
        ),
        (
            "sidebar.archivedProjects",
            "Sidebar: restore an archived project",
        ),
        ("sidebar.rename", "Sidebar: rename the selected chat"),
        ("sidebar.context", "Sidebar: open the context menu"),
        (
            "sidebar.group",
            "Sidebar: switch between projects and accounts",
        ),
        ("sidebar.filter", "Sidebar: filter chats"),
        (
            "sidebar.filterHistory",
            "Sidebar: apply or clear recent chat filters",
        ),
        ("sidebar.clearFilter", "Sidebar: clear the chat filter"),
        ("sidebar.archiveRead", "Sidebar: archive read idle chats"),
        ("sidebar.filterTag", "Sidebar: filter chats by tag"),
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
    state.pinned_projects = prefs.pinned_projects.iter().copied().collect();
    state.archived_projects = prefs.archived_projects.iter().copied().collect();
    state.pinned = prefs.pinned_sessions.iter().copied().collect();
    state.snoozed = prefs
        .snoozed_sessions
        .iter()
        .map(|(session, snooze)| {
            (
                *session,
                Snooze {
                    until: snooze.until,
                    attention: snooze.attention.clone(),
                },
            )
        })
        .collect();
    state.by_account = prefs.sidebar_by_account;
    state.recent_chat_filters = normalize_filter_history(prefs.recent_chat_filters.iter().cloned());
    state.shape_revision += 1;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.sidebar_open = state.open;
    prefs.collapsed_projects = state.collapsed.iter().copied().collect();
    prefs.collapsed_projects.sort_unstable();
    prefs.pinned_projects = state.pinned_projects.iter().copied().collect();
    prefs.pinned_projects.sort_unstable();
    prefs.archived_projects = state.archived_projects.iter().copied().collect();
    prefs.archived_projects.sort_unstable();
    prefs.pinned_sessions = state.pinned.iter().copied().collect();
    prefs.pinned_sessions.sort_unstable();
    prefs.snoozed_sessions = state
        .snoozed
        .iter()
        .map(|(session, snooze)| {
            (
                *session,
                crate::prefs::SnoozedSession {
                    until: snooze.until,
                    attention: snooze.attention.clone(),
                },
            )
        })
        .collect();
    prefs.sidebar_by_account = state.by_account;
    prefs.recent_chat_filters = state.recent_chat_filters.clone();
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
    let mut actions: Vec<Action> = candidates
        .into_iter()
        .map(|session| Action::Effect(Effect::Engine(EngineCommand::ArchiveSession { session })))
        .collect();
    actions.push(notify(
        NoticeLevel::Success,
        format!("Archived {}. /unarchive restores them.", chats(count)),
    ));
    actions
}

fn row_command(row: Row) -> Option<Action> {
    match row {
        Row::Section(_) => None,
        Row::Session(session) => Some(cmd("session.select", session)),
    }
}

fn row_height(row: Row) -> u16 {
    match row {
        Row::Section(_) => 1,
        Row::Session(_) => 2,
    }
}

fn first_session_index(rows: &[Row]) -> usize {
    rows.iter()
        .position(|row| matches!(row, Row::Session(_)))
        .unwrap_or(0)
}

fn step_session_row(rows: &[Row], selected: usize, delta: isize) -> Option<Row> {
    let sessions: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(idx, row)| matches!(row, Row::Session(_)).then_some(idx))
        .collect();
    if sessions.is_empty() {
        return None;
    }
    let pos = sessions
        .iter()
        .position(|&idx| idx == selected)
        .unwrap_or_else(|| if delta >= 0 { 0 } else { sessions.len() - 1 });
    let next = (pos as isize + delta).clamp(0, sessions.len() as isize - 1) as usize;
    rows.get(sessions[next]).copied()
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
        .unwrap_or_else(|| first_session_index(rows));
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

fn first_visible_row(rows: &[Row], selected: usize, height: u16) -> usize {
    if rows.is_empty() || height == 0 {
        return 0;
    }
    let target = selected.min(rows.len() - 1);
    let mut start = target;
    let mut used = row_height(rows[target]);
    while start > 0 {
        let prev = row_height(rows[start - 1]);
        if used + prev > height {
            break;
        }
        used += prev;
        start -= 1;
    }
    let mut total_from_zero = 0u16;
    for &row in &rows[..=target] {
        total_from_zero = total_from_zero.saturating_add(row_height(row));
    }
    if total_from_zero <= height {
        return 0;
    }
    start
}

struct TreeLayout {
    history_slice: std::ops::Range<usize>,
    working_slice: std::ops::Range<usize>,
    history_area: Rect,
    working_rule: Option<Rect>,
    working_area: Rect,
}

fn split_tree_sections(rows: &[Row], tree: Rect) -> TreeLayout {
    let working_start = rows
        .iter()
        .position(|row| *row == Row::Section(Section::Working));
    let (history_slice, working_slice) = match working_start {
        Some(idx) => (0..idx, idx..rows.len()),
        None => (0..rows.len(), rows.len()..rows.len()),
    };
    if working_slice.is_empty() || tree.is_empty() {
        return TreeLayout {
            history_slice,
            working_slice,
            history_area: tree,
            working_rule: None,
            working_area: Rect::default(),
        };
    }
    let working_needed: u16 = rows[working_slice.clone()]
        .iter()
        .map(|&row| row_height(row))
        .sum();
    if history_slice.is_empty() {
        return TreeLayout {
            history_slice,
            working_slice,
            history_area: Rect::default(),
            working_rule: None,
            working_area: tree,
        };
    }
    let has_rule = tree.height >= 5;
    let rule_h = u16::from(has_rule);
    let max_working = (tree.height.saturating_sub(rule_h) / 2).max(3.min(tree.height));
    let working_h = working_needed.min(max_working).min(tree.height);
    let history_h = tree.height.saturating_sub(working_h + rule_h);
    let history_area = Rect::new(tree.x, tree.y, tree.width, history_h);
    let working_rule = has_rule.then(|| Rect::new(tree.x, history_area.bottom(), tree.width, 1));
    let working_y = history_area.bottom() + rule_h;
    let working_area = Rect::new(tree.x, working_y, tree.width, working_h);
    TreeLayout {
        history_slice,
        working_slice,
        history_area,
        working_rule,
        working_area,
    }
}

fn max_scroll_for(sub: &[Row], height: u16) -> usize {
    if sub.is_empty() || height == 0 {
        return 0;
    }
    let mut start = sub.len();
    let mut used = 0u16;
    while start > 0 {
        let h = row_height(sub[start - 1]);
        if used + h > height {
            break;
        }
        used += h;
        start -= 1;
    }
    start.min(sub.len().saturating_sub(1))
}

fn clamp_scroll_to_cursor(sub: &[Row], scroll: usize, target: usize, height: u16) -> usize {
    let max_scroll = max_scroll_for(sub, height);
    let mut scroll = scroll.min(max_scroll);
    if sub.is_empty() || height == 0 {
        return 0;
    }
    let target = target.min(sub.len() - 1);
    if target < scroll {
        scroll = target;
    } else {
        let mut used = 0u16;
        for &row in &sub[scroll..=target] {
            used = used.saturating_add(row_height(row));
        }
        if used > height {
            scroll = first_visible_row(sub, target, height);
        }
    }
    scroll.min(max_scroll)
}

fn push_section_spans(
    rows: &[Row],
    slice: std::ops::Range<usize>,
    first: usize,
    area: Rect,
    out: &mut Vec<(usize, Row, Rect)>,
) {
    if slice.is_empty() || area.is_empty() {
        return;
    }
    let sub = &rows[slice.clone()];
    let first = first.min(max_scroll_for(sub, area.height));
    let mut y = area.y;
    for (offset, &row) in sub.iter().enumerate().skip(first) {
        if y >= area.bottom() {
            break;
        }
        let h = row_height(row).min(area.bottom() - y);
        out.push((
            slice.start + offset,
            row,
            Rect::new(area.x, y, area.width, h),
        ));
        y = y.saturating_add(h);
    }
}

fn visible_row_spans(
    rows: &[Row],
    selected: usize,
    history_scroll: usize,
    tree: Rect,
) -> Vec<(usize, Row, Rect)> {
    if rows.is_empty() || tree.is_empty() {
        return Vec::new();
    }
    let layout = split_tree_sections(rows, tree);
    let mut out = Vec::new();
    let history_sub = &rows[layout.history_slice.clone()];
    let history_first = history_scroll.min(max_scroll_for(history_sub, layout.history_area.height));
    push_section_spans(
        rows,
        layout.history_slice,
        history_first,
        layout.history_area,
        &mut out,
    );
    let working_sub = &rows[layout.working_slice.clone()];
    let working_selected = if layout.working_slice.contains(&selected) {
        selected - layout.working_slice.start
    } else {
        0
    };
    let working_first =
        first_visible_row(working_sub, working_selected, layout.working_area.height);
    push_section_spans(
        rows,
        layout.working_slice,
        working_first,
        layout.working_area,
        &mut out,
    );
    out
}

fn truncate_display_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.width() <= max_width {
        return text.to_owned();
    }
    if max_width == 1 {
        return "…".into();
    }
    let mut out = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if width + ch_width + 1 > max_width {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push('…');
    out
}

fn format_project_device(project: &str, device: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let sep = " · ";
    let sep_w = sep.width();
    let project_w = project.width();
    let device_w = device.width();
    if project_w + sep_w + device_w <= budget {
        return format!("{project}{sep}{device}");
    }
    if budget <= sep_w + 2 {
        return truncate_display_width(project, budget);
    }
    let avail = budget - sep_w;
    let project_budget = if project_w <= avail / 2 {
        project_w
    } else if device_w <= avail / 2 {
        avail - device_w
    } else {
        (avail * 55 / 100).max(2).min(avail - 2)
    };
    let device_budget = avail.saturating_sub(project_budget);
    format!(
        "{}{sep}{}",
        truncate_display_width(project, project_budget),
        truncate_display_width(device, device_budget),
    )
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

fn menu_items(row: Row) -> &'static [(&'static str, &'static str)] {
    match row {
        Row::Section(_) => &[],
        Row::Session(_) => &[
            ("Pin or unpin", "sidebar.pin"),
            ("Rename", "session.rename"),
            ("Move to project", "session.move"),
            ("Snooze", "session.snooze"),
            ("Archive", "session.archive"),
            ("Delete", "session.delete"),
            ("Copy path", "session.copyPath"),
            ("Fork", "session.fork"),
            ("Open in CLI", "session.openInCli"),
            ("Tag", "session.tag"),
        ],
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
        Row::Session(session) => cmd(id, session),
        Row::Section(_) => return Vec::new(),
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

fn normalize_filter_history(filters: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for filter in filters {
        let filter = filter.trim();
        if filter.is_empty() || normalized.iter().any(|known| known == filter) {
            continue;
        }
        normalized.push(filter.to_owned());
        if normalized.len() == RECENT_FILTER_LIMIT {
            break;
        }
    }
    normalized
}

fn remember_filter(state: &mut State, value: &str) -> bool {
    let value = value.trim();
    if value.is_empty()
        || state
            .recent_chat_filters
            .first()
            .is_some_and(|first| first == value)
    {
        return false;
    }
    state.recent_chat_filters.retain(|known| known != value);
    state.recent_chat_filters.insert(0, value.to_owned());
    state.recent_chat_filters.truncate(RECENT_FILTER_LIMIT);
    true
}

fn set_filter(state: &mut State, value: &str) -> Vec<Action> {
    let value = value.trim().to_owned();
    let clearing = value.is_empty();
    let remember = !clearing && remember_filter(state, &value);
    if state.filter != value {
        state.filter = value;
        state.shape_revision += 1;
        state.cursor = None;
    }
    let mut actions = Vec::new();
    if clearing {
        actions.push(Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Cleared the chat filter.".into(),
        }));
    } else if remember {
        actions.push(Action::Effect(Effect::SavePrefs));
    }
    actions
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
                state.by_account = !state.by_account;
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
            "sidebar.clearFilter" => {
                if state.tag_filter.take().is_some() {
                    state.shape_revision += 1;
                }
                return set_filter(state, "");
            }
            "sidebar.pinProject" => {
                let project = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or_else(|| {
                        cx.model
                            .active
                            .and_then(|session| cx.model.session(session))
                            .map(|meta| meta.project)
                    });
                if let Some(project) = project.filter(|&id| cx.model.project(id).is_some()) {
                    let pinned = !state.pinned_projects.remove(&project);
                    if pinned {
                        state.pinned_projects.insert(project);
                    }
                    state.shape_revision += 1;
                    let name = &cx.model.project(project).unwrap().name;
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        notify(
                            NoticeLevel::Success,
                            if pinned {
                                format!("Pinned project {name}.")
                            } else {
                                format!("Unpinned project {name}.")
                            },
                        ),
                    ];
                }
            }
            "sidebar.archiveProject" => {
                let project = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or_else(|| {
                        cx.model
                            .active
                            .and_then(|session| cx.model.session(session))
                            .map(|meta| meta.project)
                    });
                if let Some(project) = project.filter(|&id| cx.model.project(id).is_some()) {
                    let archived = !state.archived_projects.remove(&project);
                    if archived {
                        state.archived_projects.insert(project);
                    }
                    state.shape_revision += 1;
                    let name = &cx.model.project(project).unwrap().name;
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        notify(
                            NoticeLevel::Success,
                            if archived {
                                format!("Archived project {name}.")
                            } else {
                                format!("Unarchived project {name}.")
                            },
                        ),
                    ];
                }
            }
            "sidebar.archivedProjects" => {
                let items: Vec<_> = cx
                    .model
                    .projects()
                    .filter(|project| state.archived_projects.contains(&project.id))
                    .map(|project| {
                        picker::Item::new(project.id.to_string(), &project.name)
                            .detail(project.root.display().to_string())
                    })
                    .collect();
                if items.is_empty() {
                    return vec![notify(NoticeLevel::Info, "No archived projects.")];
                }
                return vec![Action::OpenPicker(picker::Spec {
                    title: "Restore archived project".into(),
                    kind: picker::Kind::Search {
                        items: items.into_iter().collect(),
                        initial: String::new(),
                    },
                    purpose: picker::Purpose::Module {
                        owner: "sidebar",
                        tag: "unarchive-project".into(),
                    },
                })];
            }
            "sidebar.rename" => {
                if let Some(Row::Session(session)) = rows.get(selected) {
                    return vec![cmd("session.rename", *session)];
                }
                return vec![notify(
                    NoticeLevel::Info,
                    "Select a chat before renaming it.",
                )];
            }
            "sidebar.pin" => {
                let session = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or(cx.model.active);
                if let Some(session) = session.filter(|&id| cx.model.session(id).is_some()) {
                    if !state.pinned.remove(&session) {
                        state.pinned.insert(session);
                    }
                    state.shape_revision += 1;
                    let updated_rows = crate::sidebar::rows(state, cx.model);
                    state.cursor = if updated_rows.contains(&Row::Session(session)) {
                        Some(Row::Session(session))
                    } else {
                        updated_rows
                            .iter()
                            .copied()
                            .find(|row| matches!(row, Row::Session(_)))
                    };
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
            }
            "sidebar.expand" | "sidebar.more" => {}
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
            "sidebar.filterHistory" => {
                if state.recent_chat_filters.is_empty() {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No recent chat filters yet.".into(),
                    })];
                }
                let mut items: Vec<_> = state
                    .recent_chat_filters
                    .iter()
                    .map(|query| picker::Item::new(query.clone(), query))
                    .collect();
                items.push(picker::Item::new("", "Clear filter history"));
                return vec![Action::OpenPicker(Spec {
                    title: "Recent chat filters".into(),
                    kind: Kind::List(items),
                    purpose: Purpose::Module {
                        owner: "sidebar",
                        tag: "filter-history".into(),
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
            if tag == "filter-history" {
                if !value.is_empty() {
                    return set_filter(state, &value);
                }
                state.recent_chat_filters.clear();
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Cleared the recent chat filter history.".into(),
                    }),
                ];
            }
            if tag == "filter" {
                return set_filter(state, &value);
            }
            if tag == ARCHIVE_READ && value != "cancel" {
                return archive_read(state, cx, &value);
            }
            if tag == "unarchive-project"
                && let Ok(project) = value.parse::<ProjectId>()
                && state.archived_projects.remove(&project)
            {
                state.shape_revision += 1;
                let name = cx
                    .model
                    .project(project)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| "project".into());
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(NoticeLevel::Success, format!("Unarchived project {name}.")),
                ];
            }
        }
        Msg::Reveal(session) => {
            let row = Row::Session(session);
            state.cursor = rows.contains(&row).then_some(row).or_else(|| {
                rows.iter()
                    .copied()
                    .find(|row| matches!(row, Row::Session(_)))
            });
            if let Some(area) = cx.layout.sidebar
                && let Some(target_row) = state.cursor
                && let Some(target_idx) = rows.iter().position(|&r| r == target_row)
            {
                let tree = areas(
                    area,
                    cx.model.usage_accounts().count(),
                    state.tag_filter.is_some(),
                )
                .tree;
                let layout = split_tree_sections(&rows, tree);
                if layout.history_slice.contains(&target_idx) {
                    state.history_scroll = clamp_scroll_to_cursor(
                        &rows[layout.history_slice.clone()],
                        state.history_scroll,
                        target_idx - layout.history_slice.start,
                        layout.history_area.height,
                    );
                }
            }
        }
        Msg::Key(key) => {
            let next_cursor = match key.code {
                KeyCode::Down => step_session_row(&rows, selected, 1),
                KeyCode::Up => step_session_row(&rows, selected, -1),
                KeyCode::PageDown => step_session_row(&rows, selected, 5),
                KeyCode::PageUp => step_session_row(&rows, selected, -5),
                KeyCode::Home => rows
                    .iter()
                    .copied()
                    .find(|row| matches!(row, Row::Session(_))),
                KeyCode::End => rows
                    .iter()
                    .rev()
                    .copied()
                    .find(|row| matches!(row, Row::Session(_))),
                KeyCode::Esc => return vec![Action::Focus(Focus::Composer)],
                KeyCode::Char('?') => return vec![Action::Command(Command::new("help.open"))],
                KeyCode::Enter => {
                    return rows
                        .get(selected)
                        .copied()
                        .and_then(row_command)
                        .into_iter()
                        .collect();
                }
                _ => return Vec::new(),
            };
            state.cursor = next_cursor;
            if let Some(area) = cx.layout.sidebar
                && let Some(target_row) = state.cursor
                && let Some(target_idx) = rows.iter().position(|&r| r == target_row)
            {
                let tree = areas(
                    area,
                    cx.model.usage_accounts().count(),
                    state.tag_filter.is_some(),
                )
                .tree;
                let layout = split_tree_sections(&rows, tree);
                if layout.history_slice.contains(&target_idx) {
                    state.history_scroll = clamp_scroll_to_cursor(
                        &rows[layout.history_slice.clone()],
                        state.history_scroll,
                        target_idx - layout.history_slice.start,
                        layout.history_area.height,
                    );
                }
            }
        }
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
                state.tag_filter.is_some(),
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
                let layout = split_tree_sections(&rows, tree);
                let hit = visible_row_spans(&rows, selected, state.history_scroll, tree)
                    .into_iter()
                    .find(|(_, _, rect)| ui::contains(*rect, mouse.column, mouse.row))
                    .map(|(_, row, _)| row);
                match (mouse.kind, hit) {
                    (MouseEventKind::Down(MouseButton::Left), Some(row @ Row::Session(_))) => {
                        state.cursor = Some(row);
                        return row_command(row).into_iter().collect();
                    }
                    (MouseEventKind::Down(MouseButton::Right), Some(row @ Row::Session(_))) => {
                        state.cursor = Some(row);
                        return vec![Action::Command(Command::new("sidebar.context"))];
                    }
                    (MouseEventKind::ScrollUp, _) => {
                        state.history_scroll = state.history_scroll.saturating_sub(1);
                    }
                    (MouseEventKind::ScrollDown, _) => {
                        let max_scroll = max_scroll_for(
                            &rows[layout.history_slice.clone()],
                            layout.history_area.height,
                        );
                        state.history_scroll = (state.history_scroll + 1).min(max_scroll);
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
    if area.width > 0 {
        let divider_x = area.right() - 1;
        let divider_style = theme.pair(Role::Border, Role::SidebarBg);
        for y in area.y..area.bottom() {
            buf.set_stringn(divider_x, y, "│", 1, divider_style);
        }
    }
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
        state.tag_filter.is_some(),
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
        let label = if state.filter.is_empty() {
            " Chats".to_owned()
        } else {
            format!(" Chats /{}", state.filter)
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
    if let Some(tag) = state.tag_filter.as_deref()
        && !filter.is_empty()
    {
        buf.set_stringn(
            filter.x,
            filter.y,
            format!(" #{tag}"),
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
    if rows.is_empty() && state.tag_filter.is_some() && !tree.is_empty() {
        buf.set_stringn(
            tree.x,
            tree.y,
            " No matching chats",
            usize::from(tree.width),
            theme.fg(Role::TextMuted),
        );
    }
    let selected = cursor(state, cx.model, &rows);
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
    let tree_layout = split_tree_sections(&rows, tree);
    if let Some(rule) = tree_layout.working_rule
        && rule.width > 2
    {
        buf.set_stringn(
            rule.x + 1,
            rule.y,
            "─".repeat(usize::from(rule.width - 2)),
            usize::from(rule.width - 2),
            theme.fg(Role::Border),
        );
    }
    let working_count = tree_layout
        .working_slice
        .clone()
        .filter(|&i| matches!(rows[i], Row::Session(_)))
        .count();
    let device_name = cx.model.device_name();
    for (index, row, rect) in visible_row_spans(&rows, selected, state.history_scroll, tree) {
        let focused = cx.focus == Focus::Sidebar && selected == index;
        let active = matches!(row, Row::Session(session) if cx.model.active == Some(session));
        let style = if focused || active {
            theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            theme.fg(Role::Text)
        };
        buf.set_style(rect, style);
        match row {
            Row::Section(Section::Working) => {
                buf.set_stringn(
                    area.x,
                    rect.y,
                    format!(" WORKING ({working_count})"),
                    width,
                    theme.fg(Role::SidebarHeading).add_modifier(Modifier::BOLD),
                );
            }
            Row::Session(session) => {
                let Some(session) = cx.model.session(session) else {
                    continue;
                };
                let (mark, role) = match cx.model.mark(session.id) {
                    StatusMark::Idle if active => ('▸', Role::Accent),
                    StatusMark::Idle => (' ', Role::StatusIdle),
                    StatusMark::Running => ('●', Role::StatusRunning),
                    StatusMark::Waiting => ('?', Role::StatusWaiting),
                    StatusMark::Failed => ('!', Role::StatusFailed),
                    StatusMark::Unread => ('●', Role::StatusUnread),
                };
                buf.set_stringn(
                    area.x + 1,
                    rect.y,
                    mark.to_string(),
                    1,
                    style.fg(theme.color(role)),
                );

                let mut right_edge = area.right().saturating_sub(5);
                if area.width > 8 {
                    buf.set_stringn(
                        right_edge,
                        rect.y,
                        format!("{:>4}", ui::age(cx.model.now, session.updated_at)),
                        4,
                        style.fg(theme.color(Role::TextFaint)),
                    );
                }
                if state.pinned.contains(&session.id) && area.width > 12 {
                    right_edge = right_edge.saturating_sub(2);
                    buf.set_stringn(
                        right_edge,
                        rect.y,
                        "*",
                        1,
                        style.fg(theme.color(Role::Accent)),
                    );
                }
                if area.width > 14
                    && let Some(passed) = cx
                        .model
                        .transcripts
                        .get(&session.id)
                        .and_then(|transcript| transcript.latest_verification_status())
                {
                    let (vmark, vrole) = if passed {
                        ('✓', Role::Success)
                    } else {
                        ('×', Role::Error)
                    };
                    right_edge = right_edge.saturating_sub(2);
                    buf.set_stringn(
                        right_edge,
                        rect.y,
                        vmark.to_string(),
                        1,
                        style.fg(theme.color(vrole)),
                    );
                }

                let title_style = if focused || active {
                    style
                } else {
                    style.fg(theme.color(Role::Text))
                };
                let title_x = area.x + 3;
                let title_budget = usize::from(right_edge.saturating_sub(title_x + 1));
                let display_title = display_session_title(&session.title, "Untitled chat");
                let rendered_title = truncate_display_width(&display_title, title_budget);
                buf.set_stringn(title_x, rect.y, rendered_title, title_budget, title_style);

                if rect.height >= 2 {
                    let sub_y = rect.y + 1;
                    let badge = cx
                        .model
                        .account(session.account)
                        .map(|account| account.badge())
                        .unwrap_or_default();
                    let badge_x = area.right().saturating_sub(3);
                    if area.width > 8 {
                        buf.set_stringn(
                            badge_x,
                            sub_y,
                            badge,
                            2,
                            style.fg(theme.color(Role::TextFaint)),
                        );
                    }
                    let sub_x = area.x + 3;
                    let sub_budget = usize::from(badge_x.saturating_sub(sub_x + 1));
                    let project_name = cx
                        .model
                        .project(session.project)
                        .map(|project| project.name.as_str())
                        .unwrap_or("unknown");
                    let sub_style = if focused || active {
                        style
                    } else {
                        style.fg(theme.color(Role::TextFaint))
                    };
                    let tags = cx.model.session_tags(session.id);
                    if tags.is_empty() || sub_budget < 12 {
                        let meta = format_project_device(project_name, device_name, sub_budget);
                        buf.set_stringn(sub_x, sub_y, meta, sub_budget, sub_style);
                    } else {
                        let tag_badge = if tags.len() == 1 {
                            format!("#{}", tags[0])
                        } else {
                            format!("#{} +{}", tags[0], tags.len() - 1)
                        };
                        let tag_w = tag_badge.width().min(sub_budget / 3);
                        let meta_budget = sub_budget.saturating_sub(tag_w + 1);
                        let meta = format_project_device(project_name, device_name, meta_budget);
                        let (next_x, _) =
                            buf.set_stringn(sub_x, sub_y, meta, meta_budget, sub_style);
                        let remaining =
                            usize::from((sub_x + sub_budget as u16).saturating_sub(next_x + 1));
                        if remaining > 0 {
                            buf.set_stringn(
                                next_x + 1,
                                sub_y,
                                &tag_badge,
                                remaining,
                                style.fg(theme.color(Role::Accent)),
                            );
                        }
                    }
                }
            }
        }
    }
    let history_sub = &rows[tree_layout.history_slice.clone()];
    let max_scroll = max_scroll_for(history_sub, tree_layout.history_area.height);
    if max_scroll > 0 && tree_layout.history_area.height >= 2 && area.width > 4 {
        let track_h = usize::from(tree_layout.history_area.height);
        let total_rows = history_sub.len().max(1);
        let thumb_h = ((track_h * track_h) / (total_rows * 2)).clamp(1, track_h);
        let clamped = state.history_scroll.min(max_scroll);
        let thumb_y = (clamped * track_h.saturating_sub(thumb_h)) / max_scroll;
        let bar_x = area.right().saturating_sub(1);
        for offset in 0..thumb_h {
            let y = tree_layout.history_area.y + (thumb_y + offset) as u16;
            if y < tree_layout.history_area.bottom() {
                buf.set_stringn(bar_x, y, "▐", 1, theme.fg(Role::ScrollbarThumb));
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
                let (display_pct, _) = ui::usage_display(window.used_pct, cx.usage_show_remaining);
                let [filled, track] =
                    ui::meter_with_role(display_pct, 5, theme, ui::usage_role(window.used_pct));
                let reset = ui::reset_at(cx.model.now, window)
                    .map(|at| ui::until_short(cx.model.now, at))
                    .unwrap_or_default();
                let line = Line::from(vec![
                    filled,
                    track,
                    Span::styled(
                        format!(
                            " {:>4}",
                            format!("{}{:.0}%", if stale { "~" } else { "" }, display_pct)
                        ),
                        theme.fg(ui::usage_role(window.used_pct)),
                    ),
                    Span::styled(format!(" {reset:>3}"), theme.fg(Role::TextFaint)),
                ]);
                buf.set_line(area.right() - METER, y, &line, METER);
            }
            Some(_) => {}
            None => {
                let summary = cx.model.usage_summary(account.id, cx.usage_show_remaining);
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
    use super::{RECENT_CHATS_LIMIT, Row, Section, rows, sessions_in_order, snooze};
    use crate::app::{Action, Effect, update};
    use crate::commands::Command;
    use crate::testing::{booted, press, render, type_text};
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};

    #[test]
    fn verification_results_show_a_session_badge() {
        let mut state = booted(120, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.active.unwrap();
        let title = state.model.session(session).unwrap().title.clone();
        let row = |state: &_| {
            render(state)
                .lines()
                .skip(2)
                .find(|line| line.contains(&title))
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
    fn snoozed_chats_leave_the_default_project_rows() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        snooze(&mut state.sidebar, &state.model, session, None);
        assert!(!rows(&state.sidebar, &state.model).contains(&Row::Session(session)));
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
    fn recent_chat_filters_are_remembered_reapplied_and_cleared() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");

        type_text(&mut state, "/filter pricing");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        type_text(&mut state, "/filter deploy");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(state.prefs().recent_chat_filters, ["deploy", "pricing"]);

        type_text(&mut state, "/recent-filters");
        press(&mut state, "enter");
        let screen = render(&state);
        assert!(screen.contains("Recent chat filters"), "{screen}");
        assert!(screen.contains("deploy"), "{screen}");
        assert!(screen.contains("pricing"), "{screen}");
        press(&mut state, "down");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("pricing-table"));
        assert!(!render(&state).contains("deploy-preview"));
        assert_eq!(state.prefs().recent_chat_filters, ["pricing", "deploy"]);

        type_text(&mut state, "/recent-filters");
        press(&mut state, "enter");
        press(&mut state, "down");
        press(&mut state, "down");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.prefs().recent_chat_filters.is_empty());

        type_text(&mut state, "/recent-filters");
        press(&mut state, "enter");
        assert!(render(&state).contains("No recent chat filters yet"));
    }

    #[test]
    fn recent_filter_preferences_are_trimmed_deduplicated_and_capped() {
        let prefs = crate::prefs::Prefs {
            recent_chat_filters: [
                " filter-0 ".to_owned(),
                "filter-1".into(),
                "filter-1".into(),
                "   ".into(),
            ]
            .into_iter()
            .chain((2..12).map(|index| format!(" filter-{index} ")))
            .collect(),
            ..crate::prefs::Prefs::default()
        };
        let mut sidebar = crate::sidebar::State::default();
        crate::sidebar::apply_prefs(&mut sidebar, &prefs);
        let mut written = crate::prefs::Prefs::default();
        crate::sidebar::write_prefs(&sidebar, &mut written);
        assert_eq!(written.recent_chat_filters.len(), 10);
        assert_eq!(written.recent_chat_filters[0], "filter-0");
        let unique: std::collections::HashSet<_> = written.recent_chat_filters.iter().collect();
        assert_eq!(unique.len(), written.recent_chat_filters.len());
        assert!(written.recent_chat_filters.iter().all(|filter| {
            !filter.starts_with(' ') && !filter.ends_with(' ') && filter != "filter-10"
        }));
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
    fn sidebar_filter_folds_accents_and_curly_quotes() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state.model.sessions().next().unwrap().id;
        let mut renamed = state.model.session(session).unwrap().clone();
        renamed.title = "Café Ada’s Cre\u{0301}er".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(renamed));

        for query in ["cafe", "ada's", "creer"] {
            type_text(&mut state, &format!("/filter {query}"));
            press(&mut state, "enter");
            assert!(render(&state).contains("Café Ada’s Cre\u{0301}er"));
            type_text(&mut state, "/clear-filter");
            press(&mut state, "enter");
        }
    }

    #[test]
    fn sidebar_shows_chats_without_history_heading_keeps_selected_in_place_and_scrolls() {
        use ratatui::crossterm::event::KeyModifiers;
        let mut state = booted(120, 30);
        state.model.local_device_name = "laptop".into();
        press(&mut state, "ctrl+b");

        let screen = render(&state);
        assert!(!screen.contains(" HISTORY"), "{screen}");
        let working_header = screen
            .lines()
            .position(|line| line.starts_with(" WORKING"))
            .expect("WORKING section header");
        assert!(working_header > 2, "{screen}");
        assert!(!screen.contains("selected"), "{screen}");
        assert!(screen.contains(" ▸ Workspace"), "{screen}");
        assert!(screen.contains("hyperlattice · laptop"), "{screen}");
        assert!(screen.contains("api · laptop"), "{screen}");
        assert!(!screen.contains(" ▾ "));
        assert!(!screen.contains("Show more"));

        let before_rows = rows(&state.sidebar, &state.model);
        let other = state
            .model
            .sessions()
            .find(|session| session.title == "pricing-table")
            .unwrap()
            .id;
        let other_pos_before = before_rows
            .iter()
            .position(|row| *row == Row::Session(other))
            .unwrap();
        assert!(other_pos_before > 0);
        update(&mut state, Action::SelectSession(other));
        let after_rows = rows(&state.sidebar, &state.model);
        let other_pos_after = after_rows
            .iter()
            .position(|row| *row == Row::Session(other))
            .unwrap();
        assert_eq!(other_pos_after, other_pos_before);

        state.sidebar.history_scroll = 0;
        let scroll_down = Action::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: 6,
            row: 4,
            modifiers: KeyModifiers::NONE,
        });
        update(&mut state, scroll_down);
        assert!(state.sidebar.history_scroll > 0);
    }

    #[test]
    fn sidebar_renders_clean_legible_titles_for_messy_and_opaque_names() {
        let mut state = booted(120, 30);
        press(&mut state, "ctrl+b");
        let active = state.model.active.unwrap();
        let mut messy = state.model.session(active).unwrap().clone();
        messy.title =
            "<system_info>os</system_info>\n<user_request>## Fix login bug</user_request>".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(messy));
        assert!(render(&state).contains("Fix login bug"));
        assert!(!render(&state).contains("<system_info>"));

        let mut opaque = state.model.session(active).unwrap().clone();
        opaque.title = "550e8400-e29b-41d4-a716-446655440000".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(opaque));
        assert!(render(&state).contains("Untitled chat"));
        assert!(!render(&state).contains("550e8400"));
    }

    #[test]
    fn sidebar_uses_remote_node_name_when_connected_to_remote() {
        let mut state = booted(120, 30);
        state.model.local_device_name = "local-box".into();
        state.model.apply(hl_core::EngineEvent::RemoteNode {
            node: hl_core::NodeId::from_u128(7),
            name: "builder-01".into(),
            connected: true,
        });
        press(&mut state, "ctrl+b");
        let screen = render(&state);
        assert!(screen.contains("builder-01"), "{screen}");
        assert!(!screen.contains("local-box"), "{screen}");
    }

    #[test]
    fn sidebar_caps_history_chats_to_most_recent() {
        let state = booted(120, 40);
        let visible = rows(&state.sidebar, &state.model);
        let working_idx = visible
            .iter()
            .position(|row| *row == Row::Section(Section::Working))
            .unwrap_or(visible.len());
        let history_count = visible[..working_idx]
            .iter()
            .filter(|row| matches!(row, Row::Session(_)))
            .count();
        assert!(history_count <= RECENT_CHATS_LIMIT);
    }

    #[test]
    fn a_running_session_moves_into_the_working_section() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let _ = render(&state);
        let order = sessions_in_order(&state.sidebar, &state.model);
        let last = *order.last().unwrap();
        let mut bumped = state.model.session(last).unwrap().clone();
        bumped.updated_at = state.model.now + chrono::Duration::minutes(1);
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(bumped));
        state.model.apply(hl_core::EngineEvent::SessionStatus {
            session: last,
            status: hl_core::SessionStatus::Running,
        });

        let visible = rows(&state.sidebar, &state.model);
        let working_idx = visible
            .iter()
            .position(|row| *row == Row::Section(Section::Working))
            .unwrap();
        assert!(visible[working_idx + 1..].contains(&Row::Session(last)));
    }

    #[test]
    fn the_sidebar_dispatches_session_menu_commands() {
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
        update(&mut state, mouse(MouseButton::Right, 2));
        assert!(render(&state).contains("Copy path"));
        for _ in 0..6 {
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
    }

    #[test]
    fn new_sessions_skip_an_archived_active_project() {
        let mut state = booted(100, 30);
        let visible_project = state
            .model
            .projects_newest_first()
            .into_iter()
            .find(|project| project.name != "website")
            .unwrap()
            .id;
        let (website_session, website_project) = state
            .model
            .sessions()
            .find(|meta| {
                state
                    .model
                    .project(meta.project)
                    .is_some_and(|project| project.name == "website")
            })
            .map(|meta| (meta.id, meta.project))
            .unwrap();
        assert_ne!(visible_project, website_project);
        update(&mut state, Action::SelectSession(website_session));
        type_text(&mut state, "/archive-project");
        press(&mut state, "enter");

        let effects = update(&mut state, Action::Command(Command::new("session.start")));

        assert!(
            effects.contains(&Effect::Engine(hl_core::EngineCommand::CreateSession {
                account: state.model.session(website_session).unwrap().account,
                project: visible_project,
            })),
            "{effects:?}"
        );
    }

    #[test]
    fn archived_projects_hide_sessions_and_restore_through_the_picker() {
        let mut state = booted(100, 30);
        let (website_session, website_project) = state
            .model
            .sessions()
            .find(|meta| {
                state
                    .model
                    .project(meta.project)
                    .is_some_and(|project| project.name == "website")
            })
            .map(|meta| (meta.id, meta.project))
            .unwrap();
        assert!(sessions_in_order(&state.sidebar, &state.model).contains(&website_session));
        update(&mut state, Action::SelectSession(website_session));

        type_text(&mut state, "/archive-project");
        press(&mut state, "enter");

        assert!(!rows(&state.sidebar, &state.model).contains(&Row::Session(website_session)));
        assert!(!sessions_in_order(&state.sidebar, &state.model).contains(&website_session));
        assert!(state.prefs().archived_projects.contains(&website_project));
        assert!(render(&state).contains("Archived project website."));

        let prefs = state.prefs();
        let mut restarted = booted(100, 30);
        crate::sidebar::apply_prefs(&mut restarted.sidebar, &prefs);
        assert!(
            !rows(&restarted.sidebar, &restarted.model).contains(&Row::Session(website_session))
        );

        type_text(&mut state, "/archived-projects");
        press(&mut state, "enter");
        assert!(crate::picker::captures_input(&state.picker));
        assert!(render(&state).contains("website"));
        press(&mut state, "enter");

        assert!(sessions_in_order(&state.sidebar, &state.model).contains(&website_session));
        assert!(state.prefs().archived_projects.is_empty());
        assert!(render(&state).contains("Unarchived project website."));
    }

    #[test]
    fn f2_renames_the_focused_sidebar_chat() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        state.focus = crate::app::Focus::Sidebar;
        let active = state.model.active.unwrap();
        let (row, title) = rows(&state.sidebar, &state.model)
            .iter()
            .filter_map(|row| match row {
                Row::Session(session) if *session != active => {
                    Some((*row, state.model.session(*session).unwrap().title.clone()))
                }
                _ => None,
            })
            .next()
            .unwrap();
        state.sidebar.cursor = Some(row);

        press(&mut state, "f2");

        assert!(crate::picker::captures_input(&state.picker));
        assert!(render(&state).contains("Rename session"));
        assert!(render(&state).contains(&title));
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
        let landing_before = before
            .lines()
            .position(|line| line.contains("landing-copy"));
        let pricing_before = before
            .lines()
            .position(|line| line.contains("pricing-table"));
        assert!(pricing_before > landing_before);
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.pin", pinned.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        let after = render(&state);
        let landing = after.lines().position(|line| line.contains("landing-copy"));
        let pricing = after
            .lines()
            .position(|line| line.contains("pricing-table"));
        assert!(pricing < landing);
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
        let position = sessions_in_order(&state.sidebar, &state.model)
            .iter()
            .position(|&id| id == older)
            .unwrap();
        press(&mut state, &format!("alt+{}", position + 1));
        assert_eq!(state.model.active, Some(older));
    }

    #[test]
    fn every_pinned_chat_stays_visible_and_unpinning_keeps_a_valid_cursor() {
        let mut state = booted(100, 30);
        let pinned: Vec<_> = state
            .model
            .sessions()
            .filter(|session| Some(session.id) != state.model.active)
            .take(5)
            .map(|session| session.id)
            .collect();
        assert_eq!(pinned.len(), 5);
        for session in &pinned {
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.pin", session.to_string())),
            );
        }
        let visible = rows(&state.sidebar, &state.model);
        for session in &pinned {
            assert!(visible.contains(&Row::Session(*session)));
        }

        let unpinned = pinned[0];
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", unpinned.to_string())),
        );
        assert!(matches!(state.sidebar.cursor, Some(Row::Session(_))));
    }

    #[test]
    fn saved_chats_from_signed_out_accounts_stay_in_session_order() {
        let mut state = booted(100, 30);
        let saved = state
            .model
            .sessions()
            .find(|session| session.title == "deploy-preview")
            .unwrap()
            .id;
        let account = state.model.session(saved).unwrap().account;
        state
            .model
            .usage
            .insert(account, hl_core::UsageState::SignedOut);
        assert!(sessions_in_order(&state.sidebar, &state.model).contains(&saved));
    }

    #[test]
    fn the_new_button_and_the_settings_links_dispatch_their_commands() {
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
            .next()
            .unwrap()
            .chars()
            .position(|c| c == '+')
            .unwrap() as u16;
        click(&mut state, plus, 0);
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
            assert_eq!(lines[row].chars().nth(31), Some('│'));
        }
        assert_eq!(lines[0].chars().nth(31), Some('│'));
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

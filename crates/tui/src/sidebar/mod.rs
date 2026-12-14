use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::i18n::{self, Key};
use crate::model::{Model, StatusMark, normalize_tag};
use crate::picker::{self, Kind, Purpose, Spec};
use crate::prefs::{Prefs, SnoozeAttention};
use crate::{theme::Role, ui};
use hl_core::{
    AccountId, AccountSlot, EngineCommand, Notice, NoticeLevel, ProjectId, SessionId,
    SessionStatus, UsageState, fold_search_text,
};
use hl_engine::history;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use unicode_width::UnicodeWidthStr;

const INITIAL_SESSIONS: usize = 10;
const RECENT_FILTER_LIMIT: usize = 10;
const ARCHIVE_READ: &str = "archive-read";

fn project_pref_contains(set: &HashSet<ProjectId>, project: &hl_core::Project) -> bool {
    !set.is_empty()
        && (set.contains(&project.id) || set.contains(&history::legacy_project_id(&project.root)))
}

fn remove_project_pref(set: &mut HashSet<ProjectId>, project: &hl_core::Project) {
    if set.is_empty() {
        return;
    }
    set.remove(&project.id);
    set.remove(&history::legacy_project_id(&project.root));
}

#[derive(Clone, Debug)]
struct Snooze {
    until: Option<chrono::DateTime<chrono::Utc>>,
    attention: SnoozeAttention,
}

#[derive(Clone, Debug)]
pub struct State {
    open: bool,
    cursor: Option<Row>,
    collapsed: HashSet<ProjectId>,
    expanded: HashSet<ProjectId>,
    pinned_projects: HashSet<ProjectId>,
    archived_projects: HashSet<ProjectId>,
    pinned: HashSet<SessionId>,
    session_order: Vec<SessionId>,
    session_rank: HashMap<SessionId, usize>,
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
            collapsed: HashSet::new(),
            expanded: HashSet::new(),
            pinned_projects: HashSet::new(),
            archived_projects: HashSet::new(),
            pinned: HashSet::new(),
            session_order: Vec::new(),
            session_rank: HashMap::new(),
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
    model_revision: (u64, u64),
    shape_revision: u64,
    rows: Rc<Vec<Row>>,
}

#[derive(Clone, Debug)]
struct OrderCache {
    model_revision: (u64, u64),
    shape_revision: u64,
    by_account: bool,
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
    Session(SessionId),
    More(ProjectId),
}

#[derive(Clone, Copy, Debug)]
struct Menu {
    target: Row,
    selected: usize,
}

fn normalize_session_order(order: impl IntoIterator<Item = SessionId>) -> Vec<SessionId> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::new();
    for session in order {
        if seen.insert(session) {
            normalized.push(session);
        }
    }
    normalized
}

fn rebuild_session_rank(state: &mut State) {
    state.session_rank.clear();
    for (rank, &session) in state.session_order.iter().enumerate() {
        state.session_rank.insert(session, rank);
    }
    state.shape_revision += 1;
}

pub(crate) fn remove_session(state: &mut State, session: SessionId) -> bool {
    if !state.session_rank.contains_key(&session) {
        return false;
    }
    state.session_order.retain(|&id| id != session);
    rebuild_session_rank(state);
    true
}

pub(crate) fn replace_session(state: &mut State, old: SessionId, new: SessionId) -> bool {
    let mut changed = false;
    if state.pinned.remove(&old) {
        state.pinned.insert(new);
        changed = true;
    }
    if state.session_rank.contains_key(&old) {
        for id in &mut state.session_order {
            if *id == old {
                *id = new;
            }
        }
        state.session_order = normalize_session_order(state.session_order.iter().copied());
        rebuild_session_rank(state);
        return true;
    }
    if changed {
        state.shape_revision += 1;
    }
    changed
}

fn order_sessions<'a>(
    state: &State,
    sessions: impl IntoIterator<Item = &'a hl_core::SessionMeta>,
) -> Vec<&'a hl_core::SessionMeta> {
    let mut ordered: Vec<&'a hl_core::SessionMeta> = sessions.into_iter().collect();
    if state.pinned.is_empty() && state.session_rank.is_empty() {
        return ordered;
    }
    ordered.sort_by_key(|session| {
        let unpinned = !state.pinned.contains(&session.id);
        match state.session_rank.get(&session.id).copied() {
            Some(rank) => (unpinned, 0u8, rank),
            None => (unpinned, 1u8, 0usize),
        }
    });
    ordered
}

fn visible_project_groups<'a>(
    state: &State,
    model: &'a Model,
) -> Vec<(&'a hl_core::Project, Vec<&'a hl_core::SessionMeta>)> {
    let mut groups = model.session_groups_matching(|id| project_visible(state, id));
    if !state.pinned_projects.is_empty() {
        groups.sort_by_key(|(project, _)| !state.pinned_projects.contains(&project.id));
    }
    groups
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

fn matches_tag_filter(state: &State, model: &Model, session: SessionId) -> bool {
    state
        .tag_filter
        .as_deref()
        .is_none_or(|tag| model.has_tag(session, tag))
}

fn matches_session_filter(
    state: &State,
    model: &Model,
    session: &hl_core::SessionMeta,
    query: &str,
) -> bool {
    !state.snoozed.contains_key(&session.id)
        && (query.is_empty()
            || filter_case(&session.title).contains(query)
            || model
                .project(session.project)
                .is_some_and(|project| filter_case(&project.name).contains(query))
            || model
                .account(session.account)
                .is_some_and(|account| filter_case(&account.display_name()).contains(query)))
        && matches_tag_filter(state, model, session.id)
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
    {
        return Rc::clone(&cache.sessions);
    }
    let ordered = Rc::new(uncached_sessions_in_order(state, model));
    *state.order_cache.borrow_mut() = Some(OrderCache {
        model_revision,
        shape_revision: state.shape_revision,
        by_account: state.by_account,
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
    let query = if apply_filter {
        filter_case(state.filter.trim())
    } else {
        String::new()
    };
    let keep = |session: &hl_core::SessionMeta| {
        if apply_filter {
            matches_session_filter(state, model, session, &query)
        } else {
            !state.snoozed.contains_key(&session.id)
        }
    };
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .filter(|meta| !meta.archived && project_visible(state, meta.project) && keep(meta))
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let sessions = order_sessions(state, sessions);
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
            visible_project_groups(state, model)
                .into_iter()
                .flat_map(|(_, sessions)| order_sessions(state, sessions))
                .filter(|session| keep(session) && !grouped.contains(&session.id))
                .map(|session| session.id),
        );
        return ordered;
    }
    visible_project_groups(state, model)
        .into_iter()
        .flat_map(|(_, sessions)| order_sessions(state, sessions))
        .filter(|session| keep(session))
        .map(|session| session.id)
        .collect()
}

fn filter_case(value: &str) -> String {
    fold_search_text(value).replace('ς', "σ")
}

fn visit_visible_project_groups(
    state: &State,
    model: &Model,
    mut visit: impl FnMut(&hl_core::Project, &[usize]),
) {
    if state.pinned_projects.is_empty() {
        model.visit_session_groups_matching(|id| project_visible(state, id), visit);
        return;
    }
    model.visit_session_groups_matching(
        |id| project_visible(state, id) && state.pinned_projects.contains(&id),
        &mut visit,
    );
    model.visit_session_groups_matching(
        |id| project_visible(state, id) && !state.pinned_projects.contains(&id),
        &mut visit,
    );
}

fn filtering_active(state: &State) -> bool {
    !state.filter.trim().is_empty() || state.tag_filter.is_some()
}

fn uncached_rows(state: &State, model: &Model) -> Vec<Row> {
    let query = filter_case(state.filter.trim());
    let text_filtering = !query.is_empty();
    let filtering = text_filtering || state.tag_filter.is_some();
    let matches =
        |session: &hl_core::SessionMeta| matches_session_filter(state, model, session, &query);
    let mut rows = Vec::new();
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .filter(|meta| !meta.archived && project_visible(state, meta.project))
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        let sessions = order_sessions(state, sessions);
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
    let mut estimated = 0usize;
    visit_visible_project_groups(state, model, |_, sessions| {
        estimated += 1 + sessions.len().min(INITIAL_SESSIONS + 1);
    });
    rows.reserve(estimated);
    visit_visible_project_groups(state, model, |project, session_indices| {
        if filtering {
            let matching: Vec<_> = session_indices
                .iter()
                .map(|&idx| model.session_at(idx))
                .filter(|session| matches(session))
                .collect();
            if !matching.is_empty() {
                rows.push(Row::Project(project.id));
                rows.extend(
                    order_sessions(state, matching)
                        .into_iter()
                        .map(|session| Row::Session(session.id)),
                );
            }
            return;
        }
        rows.push(Row::Project(project.id));
        if project_pref_contains(&state.collapsed, project) {
            return;
        }
        if state.pinned.is_empty() && state.session_rank.is_empty() {
            let expanded = project_pref_contains(&state.expanded, project);
            if state.snoozed.is_empty() {
                let show_more = session_indices.len() > INITIAL_SESSIONS && !expanded;
                let limit = if show_more {
                    INITIAL_SESSIONS
                } else {
                    session_indices.len()
                };
                for &idx in &session_indices[..limit] {
                    rows.push(Row::Session(model.session_at(idx).id));
                }
                if show_more {
                    rows.push(Row::More(project.id));
                }
                return;
            }
            let mut visible = 0usize;
            let mut has_more = false;
            for &idx in session_indices {
                let id = model.session_at(idx).id;
                if state.snoozed.contains_key(&id) {
                    continue;
                }
                if !expanded && visible == INITIAL_SESSIONS {
                    has_more = true;
                    break;
                }
                rows.push(Row::Session(id));
                visible += 1;
            }
            if has_more {
                rows.push(Row::More(project.id));
            }
            return;
        }
        let mut sessions: Vec<&hl_core::SessionMeta> = session_indices
            .iter()
            .map(|&idx| model.session_at(idx))
            .filter(|session| state.snoozed.is_empty() || !state.snoozed.contains_key(&session.id))
            .collect();
        sessions = order_sessions(state, sessions);
        let pinned = sessions
            .iter()
            .take_while(|session| state.pinned.contains(&session.id))
            .count();
        let initial = pinned.max(INITIAL_SESSIONS);
        let show_more =
            sessions.len() > initial && !project_pref_contains(&state.expanded, project);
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
    });
    rows
}

fn collapsed_project_mark(
    state: &State,
    model: &Model,
    project: &hl_core::Project,
) -> Option<(char, Role)> {
    if filtering_active(state) || !project_pref_contains(&state.collapsed, project) {
        return None;
    }
    let mut best: Option<(u8, char, Role)> = None;
    for session in model.sessions_of(project.id) {
        if state.snoozed.contains_key(&session.id) {
            continue;
        }
        let candidate = match model.mark(session.id) {
            StatusMark::Waiting => (0, '?', Role::StatusWaiting),
            StatusMark::Failed => (1, '!', Role::StatusFailed),
            StatusMark::Unread => (2, '●', Role::StatusUnread),
            StatusMark::Running => (3, '●', Role::StatusRunning),
            StatusMark::Idle => continue,
        };
        if best.as_ref().is_none_or(|current| candidate.0 < current.0) {
            best = Some(candidate);
        }
    }
    best.map(|(_, mark, role)| (mark, role))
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
        ("sidebar.moveUp", "Sidebar: move chat up"),
        ("sidebar.moveDown", "Sidebar: move chat down"),
        ("sidebar.resetOrder", "Sidebar: reset custom chat order"),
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
    state.session_order = normalize_session_order(prefs.session_order.iter().copied());
    state.session_rank = state
        .session_order
        .iter()
        .enumerate()
        .map(|(rank, &session)| (session, rank))
        .collect();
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
    prefs.session_order = state.session_order.clone();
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

fn row_command(row: Row) -> Action {
    match row {
        Row::Account(_) => Action::Command(Command::new("accounts.open")),
        Row::Project(project) => cmd("sidebar.expand", project),
        Row::Session(session) => cmd("session.select", session),
        Row::More(project) => cmd("sidebar.more", project),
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
const LINKS: [(Key, &str, Option<&str>); 1] = [(Key::SidebarSettingsLink, "settings.open", None)];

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
            ("Move up", "sidebar.moveUp"),
            ("Move down", "sidebar.moveDown"),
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
        Row::Project(_) => &[
            ("Pin or unpin project", "sidebar.pinProject"),
            ("Archive project", "sidebar.archiveProject"),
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

fn tier_sessions_in_group(
    state: &State,
    model: &Model,
    meta: &hl_core::SessionMeta,
    pinned: bool,
) -> Vec<SessionId> {
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .filter(|candidate| {
                !candidate.archived
                    && project_visible(state, candidate.project)
                    && candidate.account == meta.account
                    && state.pinned.contains(&candidate.id) == pinned
            })
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
        return order_sessions(state, sessions)
            .into_iter()
            .map(|session| session.id)
            .collect();
    }
    let sessions: Vec<_> = model
        .sessions_of(meta.project)
        .into_iter()
        .filter(|candidate| state.pinned.contains(&candidate.id) == pinned)
        .collect();
    order_sessions(state, sessions)
        .into_iter()
        .map(|session| session.id)
        .collect()
}

fn move_session(
    state: &mut State,
    model: &Model,
    rows: &[Row],
    session: SessionId,
    delta: isize,
) -> Vec<Action> {
    let Some(meta) = model.session(session).filter(|meta| !meta.archived) else {
        return Vec::new();
    };
    if !rows.contains(&Row::Session(session)) {
        return vec![notify(
            NoticeLevel::Info,
            "That chat is not currently visible in the sidebar.",
        )];
    }
    let pinned = state.pinned.contains(&session);
    let visible_tier: Vec<SessionId> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Session(id) => Some(*id),
            _ => None,
        })
        .filter(|&id| {
            state.pinned.contains(&id) == pinned
                && model.session(id).is_some_and(|other| {
                    if state.by_account {
                        other.account == meta.account
                    } else {
                        other.project == meta.project
                    }
                })
        })
        .collect();
    let Some(pos) = visible_tier.iter().position(|&id| id == session) else {
        return Vec::new();
    };
    let Some(neighbor_pos) = pos.checked_add_signed(delta) else {
        return Vec::new();
    };
    let Some(&neighbor) = visible_tier.get(neighbor_pos) else {
        return Vec::new();
    };

    let mut full_tier = tier_sessions_in_group(state, model, meta, pinned);
    let (Some(src), Some(dst)) = (
        full_tier.iter().position(|&id| id == session),
        full_tier.iter().position(|&id| id == neighbor),
    ) else {
        return Vec::new();
    };
    full_tier.remove(src);
    full_tier.insert(dst, session);

    let last_ranked = full_tier
        .iter()
        .rposition(|id| state.session_rank.contains_key(id))
        .unwrap_or(0);
    let affected_end = src.max(dst).max(last_ranked);
    let prefix = &full_tier[..=affected_end];
    let prefix_set: HashSet<SessionId> = prefix.iter().copied().collect();
    let insert_at = state
        .session_order
        .iter()
        .position(|id| prefix_set.contains(id))
        .unwrap_or(state.session_order.len());
    state.session_order.retain(|id| !prefix_set.contains(id));
    let insert_at = insert_at.min(state.session_order.len());
    state
        .session_order
        .splice(insert_at..insert_at, prefix.iter().copied());
    rebuild_session_rank(state);
    state.cursor = Some(Row::Session(session));
    vec![Action::Effect(Effect::SavePrefs)]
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
                    remove_session(state, session);
                    state.shape_revision += 1;
                    state.cursor =
                        if crate::sidebar::rows(state, cx.model).contains(&Row::Session(session)) {
                            Some(Row::Session(session))
                        } else {
                            cx.model
                                .session(session)
                                .map(|meta| Row::Project(meta.project))
                        };
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
            }
            "sidebar.moveUp" | "sidebar.moveDown" => {
                let delta = if command.id == "sidebar.moveUp" {
                    -1
                } else {
                    1
                };
                let session = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or(command.target)
                    .or_else(|| {
                        if cx.focus == Focus::Sidebar {
                            match rows.get(selected) {
                                Some(Row::Session(session)) => Some(*session),
                                _ => None,
                            }
                        } else {
                            cx.model.active
                        }
                    });
                match session {
                    Some(session) => return move_session(state, cx.model, &rows, session, delta),
                    None => {
                        return vec![notify(NoticeLevel::Info, "Select a chat before moving it.")];
                    }
                }
            }
            "sidebar.resetOrder" => {
                if state.session_order.is_empty() {
                    return vec![notify(NoticeLevel::Info, "No custom chat order to reset.")];
                }
                state.session_order.clear();
                rebuild_session_rank(state);
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(NoticeLevel::Success, "Reset custom chat order."),
                ];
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
                if let Some(project) =
                    project.filter(|&id| !state.by_account && cx.model.project(id).is_some())
                {
                    if command.id == "sidebar.more" {
                        state.expanded.insert(project);
                        state.shape_revision += 1;
                        if state.cursor == Some(Row::More(project)) {
                            let ordered = order_sessions(
                                state,
                                cx.model
                                    .sessions_of(project)
                                    .into_iter()
                                    .filter(|session| !state.snoozed.contains_key(&session.id)),
                            );
                            let pinned = ordered
                                .iter()
                                .take_while(|session| state.pinned.contains(&session.id))
                                .count();
                            let initial = pinned.max(INITIAL_SESSIONS);
                            if let Some(session) = ordered.get(initial) {
                                state.cursor = Some(Row::Session(session.id));
                            }
                        }
                    } else {
                        state.cursor = Some(Row::Project(project));
                        if state.filter.is_empty() {
                            let collapsed = cx.model.project(project).is_some_and(|record| {
                                project_pref_contains(&state.collapsed, record)
                            });
                            if collapsed {
                                if let Some(record) = cx.model.project(project) {
                                    remove_project_pref(&mut state.collapsed, record);
                                }
                            } else {
                                state.collapsed.insert(project);
                            }
                            state.shape_revision += 1;
                            return vec![Action::Effect(Effect::SavePrefs)];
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
                if state.by_account {
                    if key.code == KeyCode::Left
                        && let Some(Row::Session(session)) = rows.get(selected)
                    {
                        state.cursor = cx
                            .model
                            .session(*session)
                            .map(|meta| Row::Account(meta.account));
                    }
                } else if let Some(project) = project {
                    let collapsed = cx
                        .model
                        .project(project)
                        .is_some_and(|record| project_pref_contains(&state.collapsed, record));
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
        let label = if state.by_account {
            i18n::t(cx.language, Key::SidebarAccounts).to_owned()
        } else {
            i18n::t(cx.language, Key::SidebarChats).to_owned()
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
    for (y, (label_key, _, _)) in (links.y..links.bottom()).zip(LINKS) {
        buf.set_stringn(
            links.x,
            y,
            format!(" {}", i18n::t(cx.language, label_key)),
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
            i18n::t(cx.language, Key::SidebarNoMatchingChats),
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
            i18n::t(cx.language, Key::SidebarNoChatsMatch),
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
                    let caret = if !filtering_active(state)
                        && project_pref_contains(&state.collapsed, project)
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
                    let status = collapsed_project_mark(state, cx.model, project);
                    let name_x = if status.is_some() {
                        area.x + 4
                    } else {
                        area.x + 3
                    };
                    buf.set_stringn(
                        name_x,
                        y,
                        &project.name,
                        width.saturating_sub(if status.is_some() { 7 } else { 6 }),
                        style.fg(theme.color(Role::SidebarHeading)),
                    );
                    if let Some((mark, role)) = status {
                        buf.set_stringn(
                            area.x + 2,
                            y,
                            mark.to_string(),
                            1,
                            style.fg(theme.color(role)),
                        );
                    }
                    if state.pinned_projects.contains(&project.id) && tree.width > 12 {
                        buf.set_stringn(
                            plus_column(tree).saturating_sub(2),
                            y,
                            "*",
                            1,
                            style.fg(theme.color(Role::Accent)),
                        );
                    }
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
                if tags.is_empty() || title_budget < 8 {
                    buf.set_stringn(area.x + 4, y, &session.title, title_budget, title);
                } else {
                    let tag_badge = if tags.len() == 1 {
                        format!("#{}", tags[0])
                    } else {
                        format!("#{} +{}", tags[0], tags.len() - 1)
                    };
                    let tag_w = tag_badge.width().min(title_budget / 2);
                    let max_title = title_budget.saturating_sub(tag_w + 1);
                    let (next_x, _) =
                        buf.set_stringn(area.x + 4, y, &session.title, max_title, title);
                    let remaining =
                        (area.x + 4 + title_budget as u16).saturating_sub(next_x + 1) as usize;
                    if remaining > 0 {
                        buf.set_stringn(
                            next_x + 1,
                            y,
                            &tag_badge,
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
            Row::More(_) => {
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
    buf.set_stringn(
        area.x,
        area.y,
        i18n::t(cx.language, Key::SidebarUsage),
        width,
        theme.fg(Role::TextMuted),
    );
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
    use super::{
        Focus, INITIAL_SESSIONS, Row, apply_prefs, collapsed_project_mark, rows, sessions_in_order,
        snooze,
    };
    #[cfg(target_os = "macos")]
    use super::{project_pref_contains, remove_project_pref};
    use crate::app::{Action, Effect, update};
    use crate::commands::Command;
    use crate::testing::{booted, press, render, type_text};
    use crate::theme::Role;
    use hl_core::SessionId;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_project_ids_still_match_unicode_project_state() {
        let root = std::path::PathBuf::from("/tmp/e\u{301}");
        let project = hl_core::Project {
            id: hl_engine::history::project_id(&root),
            root: root.clone(),
            name: "project".into(),
        };
        let mut saved = std::collections::HashSet::new();
        saved.insert(hl_engine::history::legacy_project_id(&root));
        assert!(project_pref_contains(&saved, &project));
        remove_project_pref(&mut saved, &project);
        assert!(saved.is_empty());
    }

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
        for _ in 0..8 {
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
    fn collapsed_projects_show_the_most_urgent_child_status() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let project = state
            .model
            .sessions()
            .find(|session| session.title == "pricing-table")
            .unwrap()
            .project;
        let sessions: Vec<_> = state
            .model
            .sessions_of(project)
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert!(sessions.len() > 1);
        let failed = sessions[0];
        let waiting = sessions[1];
        state.sidebar.collapsed.insert(project);
        for session in sessions {
            state
                .model
                .status
                .insert(session, hl_core::SessionStatus::Idle);
            state.model.unread.remove(&session);
        }
        let record = state.model.project(project).unwrap().clone();
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            None
        );

        state
            .model
            .status
            .insert(waiting, hl_core::SessionStatus::Running);
        state.model.unread.insert(failed);
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            Some(('●', Role::StatusUnread))
        );
        state
            .model
            .status
            .insert(failed, hl_core::SessionStatus::Failed);
        state.model.unread.remove(&failed);
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            Some(('!', Role::StatusFailed))
        );
        state
            .model
            .status
            .insert(waiting, hl_core::SessionStatus::WaitingPermission);
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            Some(('?', Role::StatusWaiting))
        );
        assert!(render(&state).contains("▸?"));

        snooze(&mut state.sidebar, &state.model, waiting, None);
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            Some(('!', Role::StatusFailed))
        );
        super::wake(&mut state.sidebar, waiting);
        state.sidebar.filter = "   ".into();
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            Some(('?', Role::StatusWaiting))
        );
        state.sidebar.filter = "pricing".into();
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            None
        );
        assert!(render(&state).contains("▾"));
        state.sidebar.filter.clear();
        state.sidebar.tag_filter = Some("tag".into());
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            None
        );
        state.sidebar.tag_filter = None;
        state.sidebar.collapsed.remove(&project);
        assert_eq!(
            collapsed_project_mark(&state.sidebar, &state.model, &record),
            None
        );
    }

    #[test]
    fn pinned_projects_move_to_the_top_and_unpinning_restores_activity_order() {
        let mut state = booted(100, 30);
        let project_order = |state: &crate::app::AppState| {
            rows(&state.sidebar, &state.model)
                .iter()
                .filter_map(|row| match row {
                    Row::Project(project) => {
                        Some(state.model.project(*project).unwrap().name.clone())
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let website_session = state
            .model
            .sessions()
            .find(|meta| {
                state
                    .model
                    .project(meta.project)
                    .is_some_and(|project| project.name == "website")
            })
            .map(|meta| meta.id)
            .unwrap();
        assert_ne!(project_order(&state)[0], "website");
        update(&mut state, Action::SelectSession(website_session));

        type_text(&mut state, "/pin-project");
        press(&mut state, "enter");

        assert_eq!(project_order(&state)[0], "website");
        assert!(
            state
                .prefs()
                .pinned_projects
                .contains(&state.model.session(website_session).unwrap().project)
        );
        assert!(render(&state).contains("Pinned project website."));

        type_text(&mut state, "/pin-project");
        press(&mut state, "enter");

        assert_ne!(project_order(&state)[0], "website");
        assert!(
            !state
                .prefs()
                .pinned_projects
                .contains(&state.model.session(website_session).unwrap().project)
        );
    }

    #[test]
    fn new_sessions_skip_an_archived_active_project() {
        let mut state = booted(100, 30);
        let visible_project = rows(&state.sidebar, &state.model)
            .iter()
            .filter_map(|row| match row {
                Row::Project(project) => Some(*project),
                _ => None,
            })
            .next()
            .unwrap();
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
        assert!(rows(&state.sidebar, &state.model).contains(&Row::Project(website_project)));
        update(&mut state, Action::SelectSession(website_session));

        type_text(&mut state, "/archive-project");
        press(&mut state, "enter");

        assert!(!rows(&state.sidebar, &state.model).contains(&Row::Project(website_project)));
        assert!(!rows(&state.sidebar, &state.model).contains(&Row::Session(website_session)));
        assert!(!sessions_in_order(&state.sidebar, &state.model).contains(&website_session));
        state.sidebar.by_account = true;
        state.sidebar.shape_revision += 1;
        assert!(!rows(&state.sidebar, &state.model).contains(&Row::Session(website_session)));
        state.sidebar.by_account = false;
        state.sidebar.shape_revision += 1;
        assert!(state.prefs().archived_projects.contains(&website_project));
        assert!(render(&state).contains("Archived project website."));

        let prefs = state.prefs();
        let mut restarted = booted(100, 30);
        crate::sidebar::apply_prefs(&mut restarted.sidebar, &prefs);
        assert!(
            !rows(&restarted.sidebar, &restarted.model).contains(&Row::Project(website_project))
        );

        type_text(&mut state, "/archived-projects");
        press(&mut state, "enter");
        assert!(crate::picker::captures_input(&state.picker));
        assert!(render(&state).contains("website"));
        press(&mut state, "enter");

        assert!(rows(&state.sidebar, &state.model).contains(&Row::Project(website_project)));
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

    #[test]
    fn moving_chats_up_and_down_reorders_visible_rows_and_session_navigation() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        // Pin `website` so its sessions start at index 0 for Alt+1..9 verification too.
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pinProject", project.to_string())),
        );
        let initial: Vec<_> = state
            .model
            .sessions_of(project)
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert!(initial.len() >= 3);
        let [first, second, third] = [initial[0], initial[1], initial[2]];

        state.focus = Focus::Sidebar;
        state.sidebar.cursor = Some(Row::Session(third));
        assert_eq!(press(&mut state, "shift+up"), vec![Effect::SavePrefs]);
        assert_eq!(state.sidebar.cursor, Some(Row::Session(third)));
        let order = sessions_in_order(&state.sidebar, &state.model);
        assert_eq!(&order[..3], &[first, third, second]);

        assert_eq!(press(&mut state, "shift+up"), vec![Effect::SavePrefs]);
        let order = sessions_in_order(&state.sidebar, &state.model);
        assert_eq!(&order[..3], &[third, first, second]);

        // Moving past the top of the section is a no-op.
        assert!(press(&mut state, "shift+up").is_empty());

        // session.next / session.prev and Alt+1..9 follow the custom order.
        press(&mut state, "alt+1");
        assert_eq!(state.model.active, Some(third));
        update(&mut state, Action::Command(Command::new("session.next")));
        assert_eq!(state.model.active, Some(first));
        update(&mut state, Action::Command(Command::new("session.next")));
        assert_eq!(state.model.active, Some(second));
        update(&mut state, Action::Command(Command::new("session.prev")));
        assert_eq!(state.model.active, Some(first));

        // Global Alt+Shift+Down from composer focus moves the active chat (`first`).
        state.focus = Focus::Composer;
        assert_eq!(press(&mut state, "alt+shift+down"), vec![Effect::SavePrefs]);
        let order = sessions_in_order(&state.sidebar, &state.model);
        assert_eq!(&order[..3], &[third, second, first]);

        // Slash command `/move-up` moves the active chat back up.
        type_text(&mut state, "/move-up");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        let order = sessions_in_order(&state.sidebar, &state.model);
        assert_eq!(&order[..3], &[third, first, second]);
    }

    #[test]
    fn custom_chat_order_persists_across_restart_and_preserves_automatic_order_for_new_chats() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let initial: Vec<_> = state
            .model
            .sessions_of(project)
            .into_iter()
            .take(5)
            .map(|session| session.id)
            .collect();
        let [a, b, c, d, e] = [initial[0], initial[1], initial[2], initial[3], initial[4]];

        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", c.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        let saved_prefs = state.prefs();
        assert_eq!(saved_prefs.session_order, vec![a, c, b]);

        // Simulate restart by booting fresh state and applying saved prefs.
        let mut restarted = booted(100, 30);
        apply_prefs(&mut restarted.sidebar, &saved_prefs);
        let project_rows: Vec<_> = rows(&restarted.sidebar, &restarted.model)
            .iter()
            .filter_map(|row| match row {
                Row::Session(id)
                    if restarted
                        .model
                        .session(*id)
                        .is_some_and(|meta| meta.project == project) =>
                {
                    Some(*id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(&project_rows[..5], &[a, c, b, d, e]);

        // Untouched trailing chat `e` still rises automatically above `d` when updated,
        // while custom-ordered `[a, c, b]` stay durably ahead.
        let mut bumped = restarted.model.session(e).unwrap().clone();
        bumped.updated_at = restarted.model.now + chrono::Duration::seconds(30);
        restarted
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(bumped));

        // A newly created chat with no custom position sorts ahead of older unordered chats.
        let template = restarted.model.session(a).unwrap().clone();
        let created_id = SessionId::from_u128(0xdead_beef_0001);
        let created = hl_core::SessionMeta {
            id: created_id,
            title: "brand-new-chat".into(),
            updated_at: restarted.model.now + chrono::Duration::seconds(60),
            ..template
        };
        restarted
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(created));

        let after_new: Vec<_> = sessions_in_order(&restarted.sidebar, &restarted.model)
            .iter()
            .copied()
            .filter(|id| {
                restarted
                    .model
                    .session(*id)
                    .is_some_and(|meta| meta.project == project)
            })
            .take(6)
            .collect();
        assert_eq!(after_new, vec![a, c, b, created_id, e, d]);

        // Resetting custom order restores pure automatic ordering.
        let effects = update(
            &mut restarted,
            Action::Command(Command::new("sidebar.resetOrder")),
        );
        assert!(effects.contains(&Effect::SavePrefs));
        assert!(restarted.prefs().session_order.is_empty());
        let reset_order: Vec<_> = sessions_in_order(&restarted.sidebar, &restarted.model)
            .iter()
            .copied()
            .filter(|id| {
                restarted
                    .model
                    .session(*id)
                    .is_some_and(|meta| meta.project == project)
            })
            .take(2)
            .collect();
        assert_eq!(reset_order, vec![created_id, e]);
    }

    #[test]
    fn manual_order_respects_pinning_tiers_and_reorders_within_pinned_and_unpinned() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let initial: Vec<_> = state
            .model
            .sessions_of(project)
            .into_iter()
            .take(4)
            .map(|session| session.id)
            .collect();
        let [s0, s1, s2, s3] = [initial[0], initial[1], initial[2], initial[3]];

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", s2.to_string())),
        );
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", s3.to_string())),
        );
        // Pinned tier: [s2, s3]; unpinned tier: [s0, s1, ...]
        let before = |state: &crate::app::AppState| -> Vec<SessionId> {
            sessions_in_order(&state.sidebar, &state.model)
                .iter()
                .copied()
                .filter(|id| {
                    state
                        .model
                        .session(*id)
                        .is_some_and(|meta| meta.project == project)
                })
                .take(4)
                .collect()
        };
        assert_eq!(before(&state), vec![s2, s3, s0, s1]);

        // Reorder within pinned tier: move s3 above s2.
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", s3.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        assert_eq!(before(&state), vec![s3, s2, s0, s1]);

        // Cannot move bottom pinned chat down into unpinned tier, or top unpinned up into pinned.
        assert!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveDown", s2.to_string()))
            )
            .is_empty()
        );
        assert!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", s0.to_string()))
            )
            .is_empty()
        );
        assert_eq!(before(&state), vec![s3, s2, s0, s1]);

        // Unpinning s3 clears its stale pinned custom rank so it returns to automatic unpinned order.
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", s3.to_string())),
        );
        assert!(!state.prefs().session_order.contains(&s3));
        assert_eq!(before(&state), vec![s2, s0, s1, s3]);
    }

    #[test]
    fn manual_order_stays_robust_across_filter_snooze_archive_delete_replace_and_move() {
        let mut state = booted(100, 30);
        let website = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let other_project = state
            .model
            .projects()
            .find(|project| project.id != website)
            .unwrap()
            .id;
        let other_account = state
            .model
            .session_accounts()
            .find(|account| account.id != state.model.sessions_of(website).first().unwrap().account)
            .map(|account| account.id);
        let initial: Vec<_> = state
            .model
            .sessions_of(website)
            .into_iter()
            .take(4)
            .map(|session| session.id)
            .collect();
        let [a, b, c, d] = [initial[0], initial[1], initial[2], initial[3]];

        // Rename `a` and `c` with a shared token so filtering hides `b`.
        for (id, title) in [(a, "alpha-focus"), (c, "gamma-focus")] {
            let mut meta = state.model.session(id).unwrap().clone();
            meta.title = title.into();
            state
                .model
                .apply(hl_core::EngineEvent::SessionUpserted(meta));
        }

        // Filtered move: visible is [a, c]; moving c up places c before a while keeping b in place.
        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.filter", "focus")),
        );
        assert_eq!(
            sessions_in_order(&state.sidebar, &state.model).as_ref(),
            &vec![a, c]
        );
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", c.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        assert_eq!(
            sessions_in_order(&state.sidebar, &state.model).as_ref(),
            &vec![c, a]
        );
        update(
            &mut state,
            Action::Command(Command::new("sidebar.clearFilter")),
        );

        let website_order = |state: &crate::app::AppState| -> Vec<SessionId> {
            sessions_in_order(&state.sidebar, &state.model)
                .iter()
                .copied()
                .filter(|id| {
                    state
                        .model
                        .session(*id)
                        .is_some_and(|meta| meta.project == website)
                })
                .take(4)
                .collect()
        };
        assert_eq!(website_order(&state), vec![c, a, b, d]);

        // Snoozed chat in between: snooze `a`, move `b` up past `c`, then wake `a`.
        snooze(&mut state.sidebar, &state.model, a, None);
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", b.to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        assert!(super::wake(&mut state.sidebar, a));
        assert_eq!(website_order(&state), vec![b, c, a, d]);

        // Archived chat disappears cleanly while remaining chats keep their order.
        let mut archived_c = state.model.session(c).unwrap().clone();
        archived_c.archived = true;
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::SessionUpserted(archived_c)),
        );
        assert_eq!(&website_order(&state)[..3], &[b, a, d]);

        // Replaced chat inherits custom position.
        let replaced_id = SessionId::from_u128(0xdead_beef_0002);
        let mut replacement = state.model.session(b).unwrap().clone();
        replacement.id = replaced_id;
        let effects = update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::SessionReplaced {
                old: b,
                new: replacement,
            }),
        );
        assert!(effects.contains(&Effect::SavePrefs));
        assert_eq!(&website_order(&state)[..3], &[replaced_id, a, d]);
        assert!(!state.prefs().session_order.contains(&b));
        assert!(state.prefs().session_order.contains(&replaced_id));

        // Moving a chat to another project clears its stale custom position.
        let mut moved = state.model.session(replaced_id).unwrap().clone();
        moved.project = other_project;
        let effects = update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::SessionUpserted(moved)),
        );
        assert!(effects.contains(&Effect::SavePrefs));
        assert!(!state.prefs().session_order.contains(&replaced_id));

        // Deleting a custom-ordered chat prunes it from prefs.
        let effects = update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::SessionRemoved(a)),
        );
        assert!(effects.contains(&Effect::SavePrefs));
        assert!(!state.prefs().session_order.contains(&a));

        // Moving a custom-ordered chat to another account also clears its stale position.
        if let Some(other_account) = other_account {
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", d.to_string())),
            );
            let mut moved_account = state.model.session(d).unwrap().clone();
            moved_account.account = other_account;
            let effects = update(
                &mut state,
                Action::Engine(hl_core::EngineEvent::SessionUpserted(moved_account)),
            );
            assert!(!state.prefs().session_order.contains(&d));
            let _ = effects;
        }
    }

    #[test]
    fn manual_order_works_in_account_grouping_mode() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let account = state
            .model
            .session_accounts()
            .find(|account| {
                sessions_in_order(&state.sidebar, &state.model)
                    .iter()
                    .filter(|id| {
                        state
                            .model
                            .session(**id)
                            .is_some_and(|meta| meta.account == account.id)
                    })
                    .count()
                    >= 2
            })
            .unwrap()
            .id;
        let account_sessions = |state: &crate::app::AppState| -> Vec<SessionId> {
            sessions_in_order(&state.sidebar, &state.model)
                .iter()
                .copied()
                .filter(|id| {
                    state
                        .model
                        .session(*id)
                        .is_some_and(|meta| meta.account == account)
                })
                .take(2)
                .collect()
        };
        let before = account_sessions(&state);
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.moveUp", before[1].to_string()))
            ),
            vec![Effect::SavePrefs]
        );
        assert_eq!(account_sessions(&state), vec![before[1], before[0]]);
    }

    #[test]
    fn snapshot_from_another_engine_preserves_saved_session_order() {
        let mut state = booted(100, 30);
        let foreign = SessionId::from_u128(0xdead_beef_9999);
        let mut prefs = state.prefs();
        prefs.session_order = vec![foreign];
        apply_prefs(&mut state.sidebar, &prefs);

        let effects = update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::Snapshot(hl_core::Snapshot::default())),
        );
        assert!(!effects.contains(&Effect::SavePrefs));
        assert_eq!(state.prefs().session_order, vec![foreign]);
    }

    #[test]
    fn queued_move_command_targets_its_originating_session() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let initial: Vec<_> = state
            .model
            .sessions_of(project)
            .into_iter()
            .take(3)
            .map(|session| session.id)
            .collect();
        let [first, second, third] = [initial[0], initial[1], initial[2]];

        // Focus sidebar on `first` and make `second` active, while executing a queued
        // move command whose originating target is `third`.
        state.model.active = Some(second);
        state.focus = Focus::Sidebar;
        state.sidebar.cursor = Some(Row::Session(first));

        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::new("sidebar.moveUp").for_session(third))
            ),
            vec![Effect::SavePrefs]
        );
        let after: Vec<_> = sessions_in_order(&state.sidebar, &state.model)
            .iter()
            .copied()
            .filter(|id| {
                state
                    .model
                    .session(*id)
                    .is_some_and(|meta| meta.project == project)
            })
            .take(3)
            .collect();
        assert_eq!(after, vec![first, third, second]);
    }
}

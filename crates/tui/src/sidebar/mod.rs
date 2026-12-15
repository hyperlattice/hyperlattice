use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::i18n::{self, Key};
use crate::model::{Model, StatusMark, normalize_tag};
use crate::picker::{self, Kind, Purpose, Spec};
use crate::prefs::{Prefs, ProjectAppearance, ProjectTint, SnoozeAttention};
use crate::{theme::Role, ui};
use hl_core::{
    AccountId, AccountSlot, EngineCommand, Notice, NoticeLevel, ProjectId, SessionId,
    SessionStatus, UsageState, fold_search_text,
};
use hl_engine::history;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const INITIAL_SESSIONS: usize = 10;
const RECENT_FILTER_LIMIT: usize = 10;
const ARCHIVE_READ: &str = "archive-read";
const NEW_GROUP_PICK: &str = "\0new-group";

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

type SessionOrderPositions = Rc<HashMap<SessionId, usize>>;

#[derive(Clone, Debug)]
pub struct State {
    open: bool,
    cursor: Option<Row>,
    collapsed: HashSet<ProjectId>,
    expanded: HashSet<ProjectId>,
    pinned_projects: HashSet<ProjectId>,
    project_order: Vec<ProjectId>,
    session_order: Vec<SessionId>,
    archived_projects: HashSet<ProjectId>,
    project_appearances: HashMap<ProjectId, ProjectAppearance>,
    pinned: HashSet<SessionId>,
    archived_order: Vec<SessionId>,
    snoozed: HashMap<SessionId, Snooze>,
    session_groups: BTreeMap<String, Vec<SessionId>>,
    session_group_order: Vec<String>,
    collapsed_groups: HashSet<String>,
    resume_sessions: HashMap<SessionId, SessionId>,
    split_resume_sessions: HashMap<SessionId, SessionId>,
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
    session_order_positions: RefCell<Option<(u64, SessionOrderPositions)>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: true,
            cursor: None,
            collapsed: HashSet::new(),
            expanded: HashSet::new(),
            pinned_projects: HashSet::new(),
            project_order: Vec::new(),
            session_order: Vec::new(),
            archived_projects: HashSet::new(),
            project_appearances: HashMap::new(),
            pinned: HashSet::new(),
            archived_order: Vec::new(),
            snoozed: HashMap::new(),
            session_groups: BTreeMap::new(),
            session_group_order: Vec::new(),
            collapsed_groups: HashSet::new(),
            resume_sessions: HashMap::new(),
            split_resume_sessions: HashMap::new(),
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
            session_order_positions: RefCell::new(None),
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
    Group(u64),
    More(ProjectId),
}

#[derive(Clone, Copy, Debug)]
struct Menu {
    target: Row,
    selected: usize,
}

fn session_order_positions(state: &State) -> SessionOrderPositions {
    if let Some((revision, positions)) = state.session_order_positions.borrow().as_ref()
        && *revision == state.shape_revision
    {
        return Rc::clone(positions);
    }
    let positions = Rc::new(
        state
            .session_order
            .iter()
            .copied()
            .enumerate()
            .map(|(position, session)| (session, position))
            .collect(),
    );
    *state.session_order_positions.borrow_mut() =
        Some((state.shape_revision, Rc::clone(&positions)));
    positions
}

fn sort_sessions_by_activity(sessions: &mut [(usize, &hl_core::SessionMeta)]) {
    sessions.sort_by(|(a_index, a), (b_index, b)| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a_index.cmp(b_index))
    });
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
    if !state.session_order.is_empty() {
        let positions = session_order_positions(state);
        let key = |session: &&hl_core::SessionMeta| {
            positions.get(&session.id).copied().unwrap_or(usize::MAX)
        };
        pinned.sort_by_key(key);
        rest.sort_by_key(key);
    }
    pinned.extend(rest);
    pinned
}

fn project_order_key(state: &State, project: ProjectId) -> (bool, usize) {
    (
        !state.pinned_projects.contains(&project),
        state
            .project_order
            .iter()
            .position(|ordered| *ordered == project)
            .unwrap_or(usize::MAX),
    )
}

fn visible_project_groups<'a>(
    state: &State,
    model: &'a Model,
) -> Vec<(&'a hl_core::Project, Vec<&'a hl_core::SessionMeta>)> {
    let mut groups = model.session_groups_matching(|id| project_visible(state, id));
    groups.sort_by_key(|(project, _)| project_order_key(state, project.id));
    groups
}

fn project_visible(state: &State, project: ProjectId) -> bool {
    !state.archived_projects.contains(&project)
}

fn normalize_group_name(value: &str) -> Option<String> {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    (!normalized.is_empty()
        && normalized.chars().count() <= 60
        && !normalized.chars().any(char::is_control))
    .then_some(normalized)
}

fn group_row_id(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn group_name(state: &State, id: u64) -> Option<&str> {
    state
        .session_groups
        .keys()
        .find(|name| group_row_id(name) == id)
        .map(String::as_str)
}

fn same_aliased_session(state: &State, left: SessionId, right: SessionId) -> bool {
    left == right
        || state.resume_sessions.get(&left) == Some(&right)
        || state.resume_sessions.get(&right) == Some(&left)
}

fn session_group(state: &State, session: SessionId) -> Option<&str> {
    state.session_groups.iter().find_map(|(name, sessions)| {
        sessions
            .iter()
            .any(|member| same_aliased_session(state, *member, session))
            .then_some(name.as_str())
    })
}

pub fn session_in_group(state: &State, session: SessionId) -> bool {
    session_group(state, session).is_some()
}

fn grouped_session_ids(state: &State) -> HashSet<SessionId> {
    let mut grouped: HashSet<_> = state.session_groups.values().flatten().copied().collect();
    for (session, resume) in &state.resume_sessions {
        if grouped.contains(session) {
            grouped.insert(*resume);
        }
        if grouped.contains(resume) {
            grouped.insert(*session);
        }
    }
    grouped
}

fn ordered_group_names(state: &State) -> Vec<&str> {
    let mut names: Vec<_> = state.session_groups.keys().map(String::as_str).collect();
    if !state.session_group_order.is_empty() {
        names.sort_by_key(|name| {
            state
                .session_group_order
                .iter()
                .position(|ordered| ordered == name)
                .unwrap_or(usize::MAX)
        });
    }
    names
}

fn prune_session_group_order(state: &mut State) {
    state
        .session_group_order
        .retain(|name| state.session_groups.contains_key(name));
}

fn model_session_for_group<'a>(
    state: &State,
    model: &'a Model,
    session: SessionId,
) -> Option<&'a hl_core::SessionMeta> {
    let mut fallback = None;
    let mut active = None;
    let mut consider = |meta: Option<&'a hl_core::SessionMeta>| {
        let Some(meta) = meta else { return };
        if fallback.is_none() {
            fallback = Some(meta);
        }
        if !meta.archived {
            match active {
                None => active = Some(meta),
                Some(current) if meta.updated_at > current.updated_at => active = Some(meta),
                _ => {}
            }
        }
    };
    consider(model.session(session));
    if let Some(resume) = state.resume_sessions.get(&session) {
        consider(model.session(*resume));
    }
    let mut reverse: Vec<_> = state
        .resume_sessions
        .iter()
        .filter_map(|(live, resume)| (*resume == session).then_some(*live))
        .collect();
    reverse.sort_unstable();
    for live in reverse {
        consider(model.session(live));
    }
    active.or(fallback)
}

fn group_member_metas<'a>(
    state: &State,
    model: &'a Model,
    name: &str,
) -> Vec<&'a hl_core::SessionMeta> {
    let mut sessions: Vec<_> = state
        .session_groups
        .get(name)
        .into_iter()
        .flatten()
        .filter_map(|session| model_session_for_group(state, model, *session))
        .enumerate()
        .collect();
    sort_sessions_by_activity(&mut sessions);
    sessions.into_iter().map(|(_, session)| session).collect()
}

fn visible_group_member_metas<'a>(
    state: &State,
    model: &'a Model,
    name: &str,
) -> Vec<&'a hl_core::SessionMeta> {
    group_member_metas(state, model, name)
        .into_iter()
        .filter(|session| {
            !session.archived
                && project_visible(state, session.project)
                && !state.snoozed.contains_key(&session.id)
        })
        .collect()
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

fn ordered_grouped_sessions(
    state: &State,
    model: &Model,
    mut keep: impl FnMut(SessionId) -> bool,
) -> Vec<SessionId> {
    let mut ordered = Vec::new();
    let mut seen = HashSet::new();
    for name in ordered_group_names(state) {
        for session in pinned_first(state, group_member_metas(state, model, name)) {
            if session.archived
                || !project_visible(state, session.project)
                || !seen.insert(session.id)
                || !keep(session.id)
            {
                continue;
            }
            ordered.push(session.id);
        }
    }
    ordered
}

fn sessions_in_order_filtered(
    state: &State,
    model: &Model,
    apply_filter: bool,
) -> Vec<hl_core::SessionId> {
    let keep = |session: SessionId| {
        !state.snoozed.contains_key(&session)
            && (!apply_filter || matches_filter(state, model, session))
    };
    let mut ordered = ordered_grouped_sessions(state, model, &keep);
    let grouped: HashSet<_> = ordered.iter().copied().collect();
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .enumerate()
            .filter(|(_, meta)| {
                !meta.archived
                    && project_visible(state, meta.project)
                    && !grouped.contains(&meta.id)
                    && keep(meta.id)
            })
            .collect();
        sort_sessions_by_activity(&mut sessions);
        let sessions = pinned_first(state, sessions.into_iter().map(|(_, session)| session));
        for account in model.session_accounts() {
            ordered.extend(
                sessions
                    .iter()
                    .filter(|session| session.account == account.id)
                    .map(|session| session.id),
            );
        }
        let accounted: HashSet<_> = ordered.iter().copied().collect();
        ordered.extend(
            visible_project_groups(state, model)
                .into_iter()
                .flat_map(|(_, sessions)| pinned_first(state, sessions))
                .map(|session| session.id)
                .filter(|session| keep(*session) && !accounted.contains(session)),
        );
        return ordered;
    }
    ordered.extend(
        visible_project_groups(state, model)
            .into_iter()
            .flat_map(|(_, sessions)| pinned_first(state, sessions))
            .map(|session| session.id)
            .filter(|session| keep(*session) && !grouped.contains(session)),
    );
    ordered
}

fn filter_case(value: &str) -> String {
    fold_search_text(value).replace('ς', "σ")
}

fn visit_visible_project_groups(
    state: &State,
    model: &Model,
    mut visit: impl FnMut(&hl_core::Project, &[usize]),
) {
    if state.project_order.is_empty() {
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
        return;
    }
    let mut groups = Vec::new();
    model.visit_session_groups_matching(
        |id| project_visible(state, id),
        |project, sessions| groups.push((project.id, sessions.to_vec())),
    );
    groups.sort_by_key(|(project, _)| project_order_key(state, *project));
    for (project, sessions) in groups {
        if let Some(project) = model.project(project) {
            visit(project, &sessions);
        }
    }
}

fn filtering_active(state: &State) -> bool {
    !state.filter.trim().is_empty() || state.tag_filter.is_some()
}

fn uncached_rows(state: &State, model: &Model) -> Vec<Row> {
    let query = filter_case(state.filter.trim());
    let text_filtering = !query.is_empty();
    let filtering = text_filtering || state.tag_filter.is_some();
    let matches = |session: &hl_core::SessionMeta| {
        !state.snoozed.contains_key(&session.id)
            && (!text_filtering
                || filter_case(&session.title).contains(&query)
                || model
                    .project(session.project)
                    .is_some_and(|project| filter_case(&project.name).contains(&query))
                || model
                    .account(session.account)
                    .is_some_and(|account| filter_case(&account.display_name()).contains(&query))
                || session_group(state, session.id)
                    .is_some_and(|group| filter_case(group).contains(&query)))
            && matches_filter(state, model, session.id)
    };
    let mut rows = Vec::new();
    let grouped = grouped_session_ids(state);
    for name in ordered_group_names(state) {
        let members: Vec<_> = visible_group_member_metas(state, model, name);
        if members.is_empty() {
            continue;
        }
        let matching: Vec<_> = pinned_first(state, members)
            .into_iter()
            .filter(|session| matches(session))
            .collect();
        if filtering && matching.is_empty() {
            continue;
        }
        rows.push(Row::Group(group_row_id(name)));
        if !filtering && state.collapsed_groups.contains(name) {
            continue;
        }
        rows.extend(matching.into_iter().map(|session| Row::Session(session.id)));
    }
    if state.by_account {
        let mut sessions: Vec<_> = model
            .sessions()
            .enumerate()
            .filter(|(_, meta)| {
                !meta.archived
                    && project_visible(state, meta.project)
                    && !grouped.contains(&meta.id)
            })
            .collect();
        sort_sessions_by_activity(&mut sessions);
        let sessions = pinned_first(state, sessions.into_iter().map(|(_, session)| session));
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
    model.visit_session_groups_matching(
        |id| project_visible(state, id),
        |_, sessions| {
            estimated += 1 + sessions.len().min(INITIAL_SESSIONS + 1);
        },
    );
    rows.reserve(estimated);
    visit_visible_project_groups(state, model, |project, session_indices| {
        if filtering {
            let start = rows.len();
            rows.push(Row::Project(project.id));
            for session in pinned_first(
                state,
                session_indices.iter().map(|&idx| model.session_at(idx)),
            ) {
                if !grouped.contains(&session.id) && matches(session) {
                    rows.push(Row::Session(session.id));
                }
            }
            if rows.len() == start + 1 {
                rows.pop();
            }
            return;
        }
        rows.push(Row::Project(project.id));
        if project_pref_contains(&state.collapsed, project) {
            return;
        }
        if state.pinned.is_empty() && state.session_order.is_empty() && grouped.is_empty() {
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
            .filter(|session| !grouped.contains(&session.id))
            .filter(|session| state.snoozed.is_empty() || !state.snoozed.contains_key(&session.id))
            .collect();
        sessions = pinned_first(state, sessions);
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

fn status_mark_summary(mark: StatusMark) -> Option<(u8, char, Role)> {
    match mark {
        StatusMark::Waiting => Some((0, '?', Role::StatusWaiting)),
        StatusMark::Failed => Some((1, '!', Role::StatusFailed)),
        StatusMark::Unread => Some((2, '●', Role::StatusUnread)),
        StatusMark::Running => Some((3, '●', Role::StatusRunning)),
        StatusMark::Idle => None,
    }
}

fn most_urgent_mark<'a>(
    sessions: impl IntoIterator<Item = &'a hl_core::SessionMeta>,
    model: &Model,
) -> Option<(char, Role)> {
    let mut best: Option<(u8, char, Role)> = None;
    for session in sessions {
        let Some(candidate) = status_mark_summary(model.mark(session.id)) else {
            continue;
        };
        if best.as_ref().is_none_or(|current| candidate.0 < current.0) {
            best = Some(candidate);
        }
    }
    best.map(|(_, mark, role)| (mark, role))
}

fn collapsed_project_mark(
    state: &State,
    model: &Model,
    project: &hl_core::Project,
) -> Option<(char, Role)> {
    if filtering_active(state) || !project_pref_contains(&state.collapsed, project) {
        return None;
    }
    let grouped = grouped_session_ids(state);
    most_urgent_mark(
        model.sessions_of(project.id).into_iter().filter(|session| {
            !grouped.contains(&session.id) && !state.snoozed.contains_key(&session.id)
        }),
        model,
    )
}

fn collapsed_group_mark(state: &State, model: &Model, name: &str) -> Option<(char, Role)> {
    if filtering_active(state) || !state.collapsed_groups.contains(name) {
        return None;
    }
    most_urgent_mark(visible_group_member_metas(state, model, name), model)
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
        unread: model.read_state_unread(session),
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

pub fn replace_session_order(state: &mut State, old: SessionId, new: SessionId) -> bool {
    let mut changed = false;
    if state.session_order.contains(&old) {
        for ordered in &mut state.session_order {
            if *ordered == old {
                *ordered = new;
            }
        }
        let mut seen = HashSet::new();
        state.session_order.retain(|session| seen.insert(*session));
        changed = true;
    }
    for members in state.session_groups.values_mut() {
        if !members.contains(&old) {
            continue;
        }
        for member in &mut *members {
            if *member == old {
                *member = new;
            }
        }
        let mut seen = HashSet::new();
        members.retain(|session| seen.insert(*session));
        changed = true;
    }
    if state.resume_sessions.remove(&old).is_some() {
        changed = true;
    }
    if let Some(resume) = state.split_resume_sessions.remove(&old) {
        state.split_resume_sessions.insert(new, resume);
        changed = true;
    }
    for resume in state.split_resume_sessions.values_mut() {
        if *resume == old {
            *resume = new;
            changed = true;
        }
    }
    if changed {
        state.shape_revision += 1;
    }
    changed
}

pub fn remove_session(state: &mut State, session: SessionId) -> bool {
    let removed = remove_session_from_groups(state, session);
    let aliases = state.resume_sessions.len();
    state
        .resume_sessions
        .retain(|live, resume| *live != session && *resume != session);
    let split_aliases = state.split_resume_sessions.len();
    state
        .split_resume_sessions
        .retain(|live, resume| *live != session && *resume != session);
    let aliases_changed = state.resume_sessions.len() != aliases
        || state.split_resume_sessions.len() != split_aliases;
    if removed {
        state
            .collapsed_groups
            .retain(|name| state.session_groups.contains_key(name));
        prune_session_group_order(state);
        state.shape_revision += 1;
    }
    removed || aliases_changed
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
                || (!snooze.attention.unread && model.read_state_unread(session))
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
            "sidebar.moveProjectUp",
            "Sidebar: move the selected project up",
        ),
        (
            "sidebar.moveProjectDown",
            "Sidebar: move the selected project down",
        ),
        (
            "sidebar.moveSessionUp",
            "Sidebar: move the selected chat up",
        ),
        (
            "sidebar.moveSessionDown",
            "Sidebar: move the selected chat down",
        ),
        (
            "sidebar.resetProjectOrder",
            "Sidebar: restore activity project ordering",
        ),
        (
            "sidebar.resetSessionOrder",
            "Sidebar: restore activity chat ordering",
        ),
        (
            "sidebar.archiveProject",
            "Sidebar: archive or unarchive the selected project",
        ),
        (
            "sidebar.projectIcon",
            "Sidebar: choose the selected project icon",
        ),
        (
            "sidebar.projectColor",
            "Sidebar: choose the selected project color",
        ),
        (
            "sidebar.archivedProjects",
            "Sidebar: restore an archived project",
        ),
        ("sidebar.rename", "Sidebar: rename the selected chat"),
        ("sidebar.addToGroup", "Sidebar: add chat to a group"),
        (
            "sidebar.removeFromGroup",
            "Sidebar: remove chat from its group",
        ),
        ("sidebar.moveGroupUp", "Sidebar: move a chat group up"),
        ("sidebar.moveGroupDown", "Sidebar: move a chat group down"),
        (
            "sidebar.resetGroupOrder",
            "Sidebar: restore alphabetical chat group ordering",
        ),
        ("sidebar.renameGroup", "Sidebar: rename a chat group"),
        ("sidebar.ungroup", "Sidebar: dissolve a chat group"),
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

fn normalize_session_groups(
    groups: &BTreeMap<String, Vec<SessionId>>,
) -> BTreeMap<String, Vec<SessionId>> {
    let mut normalized = BTreeMap::new();
    let mut assigned = HashSet::new();
    for (raw_name, members) in groups {
        let Some(name) = normalize_group_name(raw_name) else {
            continue;
        };
        let entry: &mut Vec<SessionId> = normalized.entry(name).or_default();
        for session in members {
            if assigned.insert(*session) && !entry.contains(session) {
                entry.push(*session);
            }
        }
    }
    normalized.retain(|_, members| !members.is_empty());
    normalized
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.open = prefs.sidebar_open;
    state.collapsed = prefs.collapsed_projects.iter().copied().collect();
    state.pinned_projects = prefs.pinned_projects.iter().copied().collect();
    let mut seen_order = HashSet::new();
    state.project_order = prefs
        .project_order
        .iter()
        .copied()
        .filter(|project| seen_order.insert(*project))
        .collect();
    let mut seen_session_order = HashSet::new();
    state.session_order = prefs
        .session_order
        .iter()
        .copied()
        .filter(|session| seen_session_order.insert(*session))
        .collect();
    state.session_groups = normalize_session_groups(&prefs.session_groups);
    for (session, resume) in &prefs.session_split_resume_ids {
        if session != resume {
            state
                .split_resume_sessions
                .entry(*session)
                .or_insert(*resume);
        }
    }
    for (session, resume) in &prefs.session_resume_ids {
        if session != resume && state.split_resume_sessions.get(session) != Some(resume) {
            state.resume_sessions.entry(*session).or_insert(*resume);
        }
    }
    let mut seen_group_order = HashSet::new();
    state.session_group_order = prefs
        .session_group_order
        .iter()
        .filter_map(|name| normalize_group_name(name))
        .filter(|name| {
            state.session_groups.contains_key(name) && seen_group_order.insert(name.clone())
        })
        .collect();
    state.collapsed_groups = prefs
        .collapsed_session_groups
        .iter()
        .filter_map(|name| normalize_group_name(name))
        .filter(|name| state.session_groups.contains_key(name))
        .collect();
    state.archived_projects = prefs.archived_projects.iter().copied().collect();
    state.project_appearances = prefs
        .project_appearances
        .iter()
        .map(|(id, appearance)| (*id, appearance.clone()))
        .collect();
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

pub fn split_active_session_aliases(state: &mut State, model: &Model) -> bool {
    let split: Vec<_> = state
        .resume_sessions
        .iter()
        .filter_map(|(live, resume)| {
            let live_active = model.session(*live).is_some_and(|meta| !meta.archived);
            let resume_active = model.session(*resume).is_some_and(|meta| !meta.archived);
            (live_active && resume_active).then_some((*live, *resume))
        })
        .collect();
    if split.is_empty() {
        return false;
    }
    for (live, resume) in split {
        state.split_resume_sessions.insert(live, resume);
        state.resume_sessions.remove(&live);
    }
    state.shape_revision += 1;
    true
}

pub fn note_session_resume(state: &mut State, session: SessionId, resume: SessionId) -> bool {
    if session == resume {
        return state.resume_sessions.remove(&session).is_some();
    }
    if state.split_resume_sessions.get(&session) == Some(&resume) {
        let removed = state.resume_sessions.remove(&session).is_some();
        if removed {
            state.shape_revision += 1;
        }
        return removed;
    }
    let previous = state.resume_sessions.insert(session, resume);
    if previous == Some(resume) {
        return false;
    }
    if let Some(old) = previous {
        let mut remapped = false;
        for members in state.session_groups.values_mut() {
            if !members.contains(&old) {
                continue;
            }
            if members.contains(&resume) {
                members.retain(|member| *member != old);
            } else {
                for member in &mut *members {
                    if *member == old {
                        *member = resume;
                    }
                }
            }
            let mut seen = HashSet::new();
            members.retain(|member| seen.insert(*member));
            remapped = true;
        }
        if remapped {
            state.shape_revision += 1;
        }
    }
    true
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.sidebar_open = state.open;
    prefs.collapsed_projects = state.collapsed.iter().copied().collect();
    prefs.collapsed_projects.sort_unstable();
    prefs.pinned_projects = state.pinned_projects.iter().copied().collect();
    prefs.pinned_projects.sort_unstable();
    prefs.project_order = state.project_order.clone();
    prefs.session_order = state.session_order.clone();
    let mut assigned = HashSet::new();
    prefs.session_groups = state
        .session_groups
        .iter()
        .filter_map(|(name, members)| {
            let members: Vec<_> = members
                .iter()
                .map(|session| {
                    state
                        .resume_sessions
                        .get(session)
                        .copied()
                        .unwrap_or(*session)
                })
                .filter(|session| assigned.insert(*session))
                .collect();
            (!members.is_empty()).then(|| (name.clone(), members))
        })
        .collect();
    let grouped_members: HashSet<_> = state.session_groups.values().flatten().copied().collect();
    prefs.session_resume_ids = state
        .resume_sessions
        .iter()
        .filter(|(session, resume)| {
            grouped_members.iter().any(|member| {
                same_aliased_session(state, *member, **session)
                    || same_aliased_session(state, *member, **resume)
            })
        })
        .map(|(session, resume)| (*session, *resume))
        .collect();
    prefs.session_split_resume_ids = state
        .split_resume_sessions
        .iter()
        .filter(|(session, resume)| session != resume)
        .map(|(session, resume)| (*session, *resume))
        .collect();
    prefs.session_group_order = state.session_group_order.clone();
    prefs.collapsed_session_groups = state.collapsed_groups.iter().cloned().collect();
    prefs.collapsed_session_groups.sort();
    prefs.archived_projects = state.archived_projects.iter().copied().collect();
    prefs.archived_projects.sort_unstable();
    prefs.project_appearances = state
        .project_appearances
        .iter()
        .map(|(id, appearance)| (*id, appearance.clone()))
        .collect();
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

pub fn set_archive_order(state: &mut State, sessions: Vec<SessionId>) {
    state.archived_order.clear();
    let mut known = HashSet::new();
    for session in sessions {
        if known.insert(session) {
            state.archived_order.push(session);
        }
    }
}

pub fn sync_archive_order(state: &mut State, model: &crate::model::Model) {
    state
        .archived_order
        .retain(|session| model.session(*session).is_some_and(|meta| meta.archived));
    let mut known: HashSet<_> = state.archived_order.iter().copied().collect();
    let missing: Vec<_> = model
        .sessions()
        .filter(|meta| meta.archived && !known.contains(&meta.id))
        .map(|meta| meta.id)
        .collect();
    for session in missing.into_iter().rev() {
        if known.insert(session) {
            state.archived_order.push(session);
        }
    }
}

pub fn replace_archived_session(state: &mut State, old: SessionId, new: SessionId) {
    if let Some(position) = state
        .archived_order
        .iter()
        .position(|session| *session == old)
    {
        state.archived_order[position] = new;
    }
}

pub fn most_recent_archived(state: &State, model: &crate::model::Model) -> Option<SessionId> {
    state
        .archived_order
        .iter()
        .rev()
        .copied()
        .find(|session| {
            model
                .session(*session)
                .is_some_and(|meta| meta.archived && project_visible(state, meta.project))
        })
        .or_else(|| {
            model
                .sessions()
                .find(|meta| meta.archived && project_visible(state, meta.project))
                .map(|meta| meta.id)
        })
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

fn project_appearance<'a>(
    state: &'a State,
    project: &hl_core::Project,
) -> Option<&'a ProjectAppearance> {
    state.project_appearances.get(&project.id).or_else(|| {
        state
            .project_appearances
            .get(&history::legacy_project_id(&project.root))
    })
}

fn project_appearance_mut<'a>(
    state: &'a mut State,
    project: &hl_core::Project,
) -> &'a mut ProjectAppearance {
    let legacy = history::legacy_project_id(&project.root);
    if legacy != project.id
        && let Some(appearance) = state.project_appearances.remove(&legacy)
    {
        state
            .project_appearances
            .entry(project.id)
            .or_insert(appearance);
    }
    state.project_appearances.entry(project.id).or_default()
}

fn prune_project_appearance(state: &mut State, project: &hl_core::Project) {
    if state
        .project_appearances
        .get(&project.id)
        .is_some_and(|appearance| appearance == &ProjectAppearance::default())
    {
        state.project_appearances.remove(&project.id);
    }
}

fn split_project_arg(arg: &str) -> (&str, Option<ProjectId>) {
    let arg = arg.trim();
    if let Ok(project) = arg.parse::<ProjectId>() {
        return ("", Some(project));
    }
    if let Some((value, suffix)) = arg.rsplit_once(' ')
        && let Ok(project) = suffix.parse::<ProjectId>()
    {
        return (value.trim(), Some(project));
    }
    (arg, None)
}

fn command_value_project(
    explicit: Option<ProjectId>,
    target: Option<hl_core::SessionId>,
    state: &State,
    cx: &UpdateCx,
) -> Option<ProjectId> {
    let session_project =
        |session: hl_core::SessionId| cx.model.session(session).map(|meta| meta.project);
    let selected_project = state.cursor.and_then(|raw| {
        let visible_rows = rows(state, cx.model);
        let effective = if visible_rows.contains(&raw) {
            Some(raw)
        } else {
            visible_rows.first().copied()
        };
        match effective {
            Some(Row::Project(project) | Row::More(project)) => Some(project),
            Some(Row::Session(session)) => session_project(session),
            Some(Row::Account(_) | Row::Group(_)) | None => None,
        }
    });
    explicit
        .or_else(|| target.and_then(session_project))
        .or(selected_project)
        .or_else(|| cx.model.active.and_then(session_project))
        .filter(|&project| cx.model.project(project).is_some())
}

fn project_icon_valid(icon: &str) -> bool {
    let count = icon.graphemes(true).count();
    let width = UnicodeWidthStr::width(icon);
    (1..=2).contains(&count) && (1..=2).contains(&width) && !icon.chars().any(char::is_control)
}

fn set_project_icon(
    state: &mut State,
    cx: &UpdateCx,
    project: ProjectId,
    value: &str,
) -> Vec<Action> {
    let Some(record) = cx.model.project(project) else {
        return vec![notify(
            NoticeLevel::Warning,
            "Choose an existing project first.",
        )];
    };
    let value = value.trim();
    let clear = value.is_empty() || value.eq_ignore_ascii_case("clear");
    if !clear && !project_icon_valid(value) {
        return vec![notify(
            NoticeLevel::Warning,
            "Project icons must fit in one or two display columns.",
        )];
    }
    {
        let appearance = project_appearance_mut(state, record);
        appearance.icon = (!clear).then(|| value.to_owned());
    }
    prune_project_appearance(state, record);
    state.shape_revision += 1;
    let name = &record.name;
    vec![
        Action::Effect(Effect::SavePrefs),
        notify(
            NoticeLevel::Success,
            if clear {
                format!("Cleared the project icon for {name}.")
            } else {
                format!("Set the project icon for {name} to {value}.")
            },
        ),
    ]
}

fn set_project_color(
    state: &mut State,
    cx: &UpdateCx,
    project: ProjectId,
    value: &str,
) -> Vec<Action> {
    let Some(record) = cx.model.project(project) else {
        return vec![notify(
            NoticeLevel::Warning,
            "Choose an existing project first.",
        )];
    };
    let value = value.trim().to_ascii_lowercase();
    let clear = value.is_empty() || value == "clear";
    let color = (!clear).then(|| ProjectTint::from_name(&value)).flatten();
    if !clear && color.is_none() {
        return vec![notify(
            NoticeLevel::Warning,
            "Use gray, red, orange, yellow, green, cyan, blue, violet, or clear.",
        )];
    }
    {
        let appearance = project_appearance_mut(state, record);
        appearance.color = color;
    }
    prune_project_appearance(state, record);
    state.shape_revision += 1;
    let name = &record.name;
    vec![
        Action::Effect(Effect::SavePrefs),
        notify(
            NoticeLevel::Success,
            if clear {
                format!("Cleared the project color for {name}.")
            } else {
                format!(
                    "Set the project color for {name} to {}.",
                    color.expect("non-clear colors parse").name()
                )
            },
        ),
    ]
}

fn project_color_role(color: ProjectTint) -> Role {
    match color {
        ProjectTint::Gray => Role::ProjectGray,
        ProjectTint::Red => Role::ProjectRed,
        ProjectTint::Orange => Role::ProjectOrange,
        ProjectTint::Yellow => Role::ProjectYellow,
        ProjectTint::Green => Role::ProjectGreen,
        ProjectTint::Cyan => Role::ProjectCyan,
        ProjectTint::Blue => Role::ProjectBlue,
        ProjectTint::Violet => Role::ProjectViolet,
    }
}

const PROJECT_COLORS: [ProjectTint; 8] = [
    ProjectTint::Gray,
    ProjectTint::Red,
    ProjectTint::Orange,
    ProjectTint::Yellow,
    ProjectTint::Green,
    ProjectTint::Cyan,
    ProjectTint::Blue,
    ProjectTint::Violet,
];

fn open_project_icon_picker(state: &State, cx: &UpdateCx, project: ProjectId) -> Vec<Action> {
    let Some(record) = cx.model.project(project) else {
        return vec![notify(
            NoticeLevel::Warning,
            "Choose an existing project first.",
        )];
    };
    let initial = project_appearance(state, record)
        .and_then(|appearance| appearance.icon.clone())
        .unwrap_or_default();
    vec![Action::OpenPicker(picker::Spec {
        title: format!("Project icon for {}", record.name),
        kind: picker::Kind::Input { initial },
        purpose: picker::Purpose::Module {
            owner: "sidebar",
            tag: format!("project-icon:{project}"),
        },
    })]
}

fn open_project_color_picker(cx: &UpdateCx, project: ProjectId) -> Vec<Action> {
    let Some(record) = cx.model.project(project) else {
        return vec![notify(
            NoticeLevel::Warning,
            "Choose an existing project first.",
        )];
    };
    let mut items: Vec<_> = PROJECT_COLORS
        .iter()
        .map(|color| picker::Item::new(color.name(), color.name()))
        .collect();
    items.push(picker::Item::new("", "Clear project color"));
    vec![Action::OpenPicker(picker::Spec {
        title: format!("Project color for {}", record.name),
        kind: picker::Kind::List(items),
        purpose: picker::Purpose::Module {
            owner: "sidebar",
            tag: format!("project-color:{project}"),
        },
    })]
}
fn project_for_command(
    command: &Command,
    rows: &[Row],
    selected: usize,
    cx: &UpdateCx,
) -> Option<ProjectId> {
    command
        .arg
        .as_deref()
        .and_then(|arg| arg.parse().ok())
        .or_else(|| match rows.get(selected) {
            Some(Row::Project(project) | Row::More(project)) => Some(*project),
            Some(Row::Session(session)) => cx.model.session(*session).map(|meta| meta.project),
            _ => None,
        })
        .or_else(|| {
            cx.model
                .active
                .and_then(|session| cx.model.session(session))
                .map(|meta| meta.project)
        })
        .filter(|project| cx.model.project(*project).is_some())
}

fn session_for_command(
    command: &Command,
    rows: &[Row],
    selected: usize,
    cx: &UpdateCx,
) -> Option<SessionId> {
    command
        .arg
        .as_deref()
        .and_then(|arg| arg.parse().ok())
        .or_else(|| match rows.get(selected) {
            Some(Row::Session(session)) => Some(*session),
            _ => None,
        })
        .or(cx.model.active)
        .filter(|session| cx.model.session(*session).is_some())
}

fn selected_project(rows: &[Row], selected: usize, model: &Model) -> Option<ProjectId> {
    match rows.get(selected) {
        Some(Row::Project(project) | Row::More(project)) => Some(*project),
        Some(Row::Session(session)) => model.session(*session).map(|meta| meta.project),
        _ => None,
    }
}

fn move_project_order(
    state: &mut State,
    model: &Model,
    rows: &[Row],
    project: ProjectId,
    down: bool,
) -> Result<(), &'static str> {
    let display: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Project(project) => Some(*project),
            _ => None,
        })
        .collect();
    let Some(display_index) = display.iter().position(|id| *id == project) else {
        return Err("Select a visible project before moving it.");
    };
    let neighbor_index = if down {
        display_index + 1
    } else {
        display_index.checked_sub(1).ok_or(if down {
            "Project is already at the bottom of its section."
        } else {
            "Project is already at the top of its section."
        })?
    };
    let Some(neighbor) = display.get(neighbor_index).copied() else {
        return Err(if down {
            "Project is already at the bottom of its section."
        } else {
            "Project is already at the top of its section."
        });
    };
    if state.pinned_projects.contains(&project) != state.pinned_projects.contains(&neighbor) {
        return Err("Pinned projects stay above unpinned projects.");
    }
    if state.project_order.is_empty() {
        state.project_order = visible_project_groups(state, model)
            .into_iter()
            .map(|(project, _)| project.id)
            .collect();
    }
    for (project, _) in visible_project_groups(state, model) {
        if !state.project_order.contains(&project.id) {
            state.project_order.push(project.id);
        }
    }
    let project_position = state
        .project_order
        .iter()
        .position(|id| *id == project)
        .expect("displayed project is ordered");
    let neighbor_position = state
        .project_order
        .iter()
        .position(|id| *id == neighbor)
        .expect("displayed project is ordered");
    state
        .project_order
        .swap(project_position, neighbor_position);
    state.shape_revision += 1;
    Ok(())
}

fn move_group_order(
    state: &mut State,
    rows: &[Row],
    group: u64,
    down: bool,
) -> Result<(), &'static str> {
    let display: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Group(group) => Some(*group),
            _ => None,
        })
        .collect();
    let Some(display_index) = display.iter().position(|id| *id == group) else {
        return Err("Select a visible chat group before moving it.");
    };
    let neighbor_index = if down {
        display_index + 1
    } else {
        display_index.checked_sub(1).ok_or(if down {
            "Chat group is already at the bottom."
        } else {
            "Chat group is already at the top."
        })?
    };
    let Some(neighbor) = display.get(neighbor_index).copied() else {
        return Err(if down {
            "Chat group is already at the bottom."
        } else {
            "Chat group is already at the top."
        });
    };
    let Some(name) = group_name(state, group).map(str::to_owned) else {
        return Err("Select a visible chat group before moving it.");
    };
    let Some(neighbor_name) = group_name(state, neighbor).map(str::to_owned) else {
        return Err("Select a visible chat group before moving it.");
    };
    if state.session_group_order.is_empty() {
        state.session_group_order = ordered_group_names(state)
            .into_iter()
            .map(str::to_owned)
            .collect();
    }
    let visible_groups: Vec<_> = ordered_group_names(state)
        .into_iter()
        .map(str::to_owned)
        .collect();
    for visible in visible_groups {
        if !state.session_group_order.contains(&visible) {
            state.session_group_order.push(visible);
        }
    }
    let group_position = state
        .session_group_order
        .iter()
        .position(|ordered| *ordered == name)
        .expect("displayed chat group is ordered");
    let neighbor_position = state
        .session_group_order
        .iter()
        .position(|ordered| *ordered == neighbor_name)
        .expect("displayed chat group is ordered");
    state
        .session_group_order
        .swap(group_position, neighbor_position);
    state.shape_revision += 1;
    Ok(())
}

fn move_session_order(
    state: &mut State,
    model: &Model,
    rows: &[Row],
    session: SessionId,
    down: bool,
) -> Result<(), &'static str> {
    let Some(meta) = model.session(session) else {
        return Err("Select a visible chat before moving it.");
    };
    let display: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Session(session) => Some(*session),
            _ => None,
        })
        .collect();
    let Some(display_index) = display.iter().position(|id| *id == session) else {
        return Err("Select a visible chat before moving it.");
    };
    let neighbor_index = if down {
        display_index + 1
    } else {
        display_index.checked_sub(1).ok_or(if down {
            "Chat is already at the bottom of its section."
        } else {
            "Chat is already at the top of its section."
        })?
    };
    let Some(neighbor) = display.get(neighbor_index).copied() else {
        return Err(if down {
            "Chat is already at the bottom of its section."
        } else {
            "Chat is already at the top of its section."
        });
    };
    let Some(neighbor_meta) = model.session(neighbor) else {
        return Err("Select a visible chat before moving it.");
    };
    let group = session_group(state, session).map(str::to_owned);
    let neighbor_group = session_group(state, neighbor).map(str::to_owned);
    let same_section = if group.is_some() || neighbor_group.is_some() {
        group == neighbor_group
    } else if state.by_account {
        neighbor_meta.account == meta.account
    } else {
        neighbor_meta.project == meta.project
    };
    if !same_section {
        return Err(if down {
            "Chat is already at the bottom of its section."
        } else {
            "Chat is already at the top of its section."
        });
    }
    if state.pinned.contains(&session) != state.pinned.contains(&neighbor) {
        return Err("Pinned chats stay above unpinned chats.");
    }
    if state.session_order.is_empty() {
        let mut sessions: Vec<_> = model.sessions().enumerate().collect();
        sort_sessions_by_activity(&mut sessions);
        state.session_order = pinned_first(state, sessions.into_iter().map(|(_, session)| session))
            .into_iter()
            .map(|session| session.id)
            .collect();
    }
    let mut section_sessions: Vec<_> = model
        .sessions()
        .enumerate()
        .filter(|(_, row_meta)| {
            let row_group = session_group(state, row_meta.id).map(str::to_owned);
            if group.is_some() || row_group.is_some() {
                row_group == group
            } else if state.by_account {
                row_meta.account == meta.account
            } else {
                row_meta.project == meta.project
            }
        })
        .collect();
    sort_sessions_by_activity(&mut section_sessions);
    for row_session in pinned_first(
        state,
        section_sessions.into_iter().map(|(_, session)| session),
    ) {
        if !state.session_order.contains(&row_session.id) {
            state.session_order.push(row_session.id);
        }
    }
    for ordered in [session, neighbor] {
        if !state.session_order.contains(&ordered) {
            state.session_order.push(ordered);
        }
    }
    let session_position = state
        .session_order
        .iter()
        .position(|id| *id == session)
        .expect("displayed chat is ordered");
    let neighbor_position = state
        .session_order
        .iter()
        .position(|id| *id == neighbor)
        .expect("displayed chat is ordered");
    state
        .session_order
        .swap(session_position, neighbor_position);
    state.shape_revision += 1;
    Ok(())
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
                && !model.read_state_unread(id)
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
        Row::Group(group) => cmd("sidebar.toggleGroup", group),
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
            ("Mark read/unread", "session.toggleRead"),
            ("Move chat up", "sidebar.moveSessionUp"),
            ("Move chat down", "sidebar.moveSessionDown"),
            ("Reset chat order", "sidebar.resetSessionOrder"),
            ("Rename", "session.rename"),
            ("Move to project", "session.move"),
            ("Add to group", "sidebar.addToGroup"),
            ("Remove from group", "sidebar.removeFromGroup"),
            ("Snooze", "session.snooze"),
            ("Archive", "session.archive"),
            ("Delete", "session.delete"),
            ("Copy path", "session.copyPath"),
            ("Copy open command", "session.copyOpenCommand"),
            ("Fork", "session.fork"),
            ("Open in CLI", "session.openInCli"),
            ("Tag", "session.tag"),
        ],
        Row::Group(_) => &[
            ("Move group up", "sidebar.moveGroupUp"),
            ("Move group down", "sidebar.moveGroupDown"),
            ("Reset group order", "sidebar.resetGroupOrder"),
            ("Rename group", "sidebar.renameGroup"),
            ("Ungroup chats", "sidebar.ungroup"),
        ],
        Row::Project(_) => &[
            ("Project icon", "sidebar.projectIcon"),
            ("Project color", "sidebar.projectColor"),
            ("Pin or unpin project", "sidebar.pinProject"),
            ("Move project up", "sidebar.moveProjectUp"),
            ("Move project down", "sidebar.moveProjectDown"),
            ("Reset project order", "sidebar.resetProjectOrder"),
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
        Row::Group(group) => cmd(id, group),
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

fn remove_session_from_groups(state: &mut State, session: SessionId) -> bool {
    let mut removed = false;
    let mut aliases = HashSet::from([session]);
    if let Some(resume) = state.resume_sessions.get(&session) {
        aliases.insert(*resume);
    }
    for (live, resume) in &state.resume_sessions {
        if *resume == session {
            aliases.insert(*live);
        }
    }
    for members in state.session_groups.values_mut() {
        let before = members.len();
        members.retain(|member| !aliases.contains(member));
        removed |= before != members.len();
    }
    state
        .session_groups
        .retain(|_, members| !members.is_empty());
    if removed {
        state
            .collapsed_groups
            .retain(|name| state.session_groups.contains_key(name));
        prune_session_group_order(state);
    }
    removed
}

fn add_session_to_group(state: &mut State, session: SessionId, name: String) {
    if session_group(state, session) == Some(name.as_str()) {
        return;
    }
    remove_session_from_groups(state, session);
    state.session_groups.entry(name).or_default().push(session);
}

fn rename_group(state: &mut State, old: &str, new: String) -> Result<bool, &'static str> {
    if old == new {
        return Ok(false);
    }
    if state.session_groups.contains_key(&new) {
        return Err("A chat group with that name already exists.");
    }
    let Some(members) = state.session_groups.remove(old) else {
        return Err("That chat group no longer exists.");
    };
    state.session_groups.insert(new.clone(), members);
    for ordered in &mut state.session_group_order {
        if ordered == old {
            *ordered = new.clone();
        }
    }
    if state.collapsed_groups.remove(old) {
        state.collapsed_groups.insert(new);
    }
    Ok(true)
}

fn group_for_command(
    command: &Command,
    rows: &[Row],
    selected: usize,
    state: &State,
) -> Option<u64> {
    command
        .arg
        .as_deref()
        .and_then(|arg| arg.parse().ok())
        .or_else(|| match rows.get(selected) {
            Some(Row::Group(group)) => Some(*group),
            _ => None,
        })
        .filter(|group| group_name(state, *group).is_some())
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
            "sidebar.projectIcon" => {
                let arg = command.arg.as_deref().unwrap_or_default();
                let (value, explicit) = split_project_arg(arg);
                let Some(project) = command_value_project(explicit, command.target, state, cx)
                else {
                    return vec![notify(
                        NoticeLevel::Warning,
                        "Choose an existing project first.",
                    )];
                };
                if value.is_empty() {
                    return open_project_icon_picker(state, cx, project);
                }
                return set_project_icon(state, cx, project, value);
            }
            "sidebar.projectColor" => {
                let arg = command.arg.as_deref().unwrap_or_default();
                let (value, explicit) = split_project_arg(arg);
                let Some(project) = command_value_project(explicit, command.target, state, cx)
                else {
                    return vec![notify(
                        NoticeLevel::Warning,
                        "Choose an existing project first.",
                    )];
                };
                if value.is_empty() {
                    return open_project_color_picker(cx, project);
                }
                return set_project_color(state, cx, project, value);
            }
            "sidebar.resetProjectOrder" => {
                if !state.project_order.is_empty() {
                    state.project_order.clear();
                    state.shape_revision += 1;
                }
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(NoticeLevel::Success, "Restored activity project ordering."),
                ];
            }
            "sidebar.resetSessionOrder" => {
                if !state.session_order.is_empty() {
                    state.session_order.clear();
                    state.shape_revision += 1;
                }
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(NoticeLevel::Success, "Restored activity chat ordering."),
                ];
            }
            "sidebar.toggleGroup" => {
                if filtering_active(state) {
                    return Vec::new();
                }
                if let Some(group) = group_for_command(&command, &rows, selected, state)
                    && let Some(name) = group_name(state, group).map(str::to_owned)
                {
                    if !state.collapsed_groups.remove(&name) {
                        state.collapsed_groups.insert(name);
                    }
                    state.shape_revision += 1;
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
            }
            "sidebar.addToGroup" => {
                if let Some(session) = session_for_command(&command, &rows, selected, cx) {
                    if state.session_groups.is_empty() {
                        return vec![Action::OpenPicker(picker::Spec {
                            title: "New chat group".into(),
                            kind: picker::Kind::Input {
                                initial: String::new(),
                            },
                            purpose: picker::Purpose::Module {
                                owner: "sidebar",
                                tag: format!("group-name:{session}"),
                            },
                        })];
                    }
                    let mut items: Vec<_> = state
                        .session_groups
                        .iter()
                        .map(|(name, members)| {
                            picker::Item::new(name.clone(), name).detail(format!(
                                "{} {}",
                                members.len(),
                                if members.len() == 1 { "chat" } else { "chats" }
                            ))
                        })
                        .collect();
                    items.push(picker::Item::new(NEW_GROUP_PICK, "New group…"));
                    return vec![Action::OpenPicker(picker::Spec {
                        title: "Add chat to group".into(),
                        kind: picker::Kind::Search {
                            items: items.into_iter().collect(),
                            initial: String::new(),
                        },
                        purpose: picker::Purpose::Module {
                            owner: "sidebar",
                            tag: format!("group-pick:{session}"),
                        },
                    })];
                }
                return vec![notify(
                    NoticeLevel::Info,
                    "Select a chat before adding it to a group.",
                )];
            }
            "sidebar.removeFromGroup" => {
                if let Some(session) = session_for_command(&command, &rows, selected, cx) {
                    if remove_session_from_groups(state, session) {
                        state.shape_revision += 1;
                        return vec![
                            Action::Effect(Effect::SavePrefs),
                            notify(NoticeLevel::Success, "Removed chat from its group."),
                        ];
                    }
                    return vec![notify(NoticeLevel::Info, "That chat is not in a group.")];
                }
            }
            "sidebar.moveGroupUp" | "sidebar.moveGroupDown" => {
                let down = command.id == "sidebar.moveGroupDown";
                if let Some(group) = group_for_command(&command, &rows, selected, state) {
                    return match move_group_order(state, &rows, group, down) {
                        Ok(()) => {
                            state.cursor = Some(Row::Group(group));
                            vec![Action::Effect(Effect::SavePrefs)]
                        }
                        Err(message) => vec![notify(NoticeLevel::Info, message)],
                    };
                }
            }
            "sidebar.resetGroupOrder" => {
                if !state.session_group_order.is_empty() {
                    state.session_group_order.clear();
                    state.shape_revision += 1;
                }
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(
                        NoticeLevel::Success,
                        "Restored alphabetical chat group ordering.",
                    ),
                ];
            }
            "sidebar.renameGroup" => {
                if let Some(group) = group_for_command(&command, &rows, selected, state)
                    && let Some(name) = group_name(state, group).map(str::to_owned)
                {
                    return vec![Action::OpenPicker(picker::Spec {
                        title: "Rename chat group".into(),
                        kind: picker::Kind::Input { initial: name },
                        purpose: picker::Purpose::Module {
                            owner: "sidebar",
                            tag: format!("group-rename:{group}"),
                        },
                    })];
                }
                return vec![notify(
                    NoticeLevel::Info,
                    "Select a chat group before renaming it.",
                )];
            }
            "sidebar.ungroup" => {
                if let Some(group) = group_for_command(&command, &rows, selected, state)
                    && let Some(name) = group_name(state, group).map(str::to_owned)
                {
                    state.session_groups.remove(&name);
                    state.collapsed_groups.remove(&name);
                    prune_session_group_order(state);
                    state.shape_revision += 1;
                    return vec![
                        Action::Effect(Effect::SavePrefs),
                        notify(NoticeLevel::Success, format!("Ungrouped chats in {name}.")),
                    ];
                }
            }
            "sidebar.moveProjectUp" | "sidebar.moveProjectDown" => {
                let down = command.id == "sidebar.moveProjectDown";
                if let Some(project) = project_for_command(&command, &rows, selected, cx) {
                    return match move_project_order(state, cx.model, &rows, project, down) {
                        Ok(()) => {
                            state.cursor = Some(Row::Project(project));
                            vec![Action::Effect(Effect::SavePrefs)]
                        }
                        Err(message) => vec![notify(NoticeLevel::Info, message)],
                    };
                }
            }
            "sidebar.moveSessionUp" | "sidebar.moveSessionDown" => {
                let down = command.id == "sidebar.moveSessionDown";
                if let Some(session) = session_for_command(&command, &rows, selected, cx) {
                    return match move_session_order(state, cx.model, &rows, session, down) {
                        Ok(()) => {
                            state.cursor = Some(Row::Session(session));
                            vec![Action::Effect(Effect::SavePrefs)]
                        }
                        Err(message) => vec![notify(NoticeLevel::Info, message)],
                    };
                }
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
                    state.cursor =
                        if crate::sidebar::rows(state, cx.model).contains(&Row::Session(session)) {
                            Some(Row::Session(session))
                        } else {
                            cx.model.session(session).map(|meta| {
                                session_group(state, session).map_or_else(
                                    || Row::Project(meta.project),
                                    |name| Row::Group(group_row_id(name)),
                                )
                            })
                        };
                    return vec![Action::Effect(Effect::SavePrefs)];
                }
            }
            "sidebar.expand" | "sidebar.more" => {
                let project = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse().ok())
                    .or_else(|| match rows.get(selected)? {
                        Row::Account(_) | Row::Group(_) => None,
                        Row::Project(project) | Row::More(project) => Some(*project),
                        Row::Session(session) => {
                            cx.model.session(*session).map(|meta| meta.project)
                        }
                    });
                if let Some(project) =
                    project.filter(|&id| !state.by_account && cx.model.project(id).is_some())
                {
                    if command.id == "sidebar.more" {
                        let more_index = rows.iter().position(|row| *row == Row::More(project));
                        state.expanded.insert(project);
                        state.shape_revision += 1;
                        if state.cursor == Some(Row::More(project))
                            && let Some(index) = more_index
                            && let Some(Row::Session(session)) =
                                crate::sidebar::rows(state, cx.model).get(index)
                        {
                            state.cursor = Some(Row::Session(*session));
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
            if let Some(session_text) = tag.strip_prefix("group-pick:") {
                let Ok(session) = session_text.parse::<SessionId>() else {
                    return Vec::new();
                };
                if value == NEW_GROUP_PICK {
                    return vec![Action::OpenPicker(picker::Spec {
                        title: "New chat group".into(),
                        kind: picker::Kind::Input {
                            initial: String::new(),
                        },
                        purpose: picker::Purpose::Module {
                            owner: "sidebar",
                            tag: format!("group-name:{session}"),
                        },
                    })];
                }
                let Some(name) = normalize_group_name(&value) else {
                    return vec![notify(NoticeLevel::Warning, "Enter a valid group name.")];
                };
                if cx.model.session(session).is_none() {
                    return vec![notify(NoticeLevel::Info, "That chat no longer exists.")];
                }
                add_session_to_group(state, session, name.clone());
                state.shape_revision += 1;
                state.cursor = Some(Row::Session(session));
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(NoticeLevel::Success, format!("Added chat to {name}.")),
                ];
            }
            if let Some(session_text) = tag.strip_prefix("group-name:") {
                let Ok(session) = session_text.parse::<SessionId>() else {
                    return Vec::new();
                };
                let Some(name) = normalize_group_name(&value) else {
                    return vec![notify(
                        NoticeLevel::Warning,
                        "Enter a non-empty group name of at most 60 characters.",
                    )];
                };
                if cx.model.session(session).is_none() {
                    return vec![notify(NoticeLevel::Info, "That chat no longer exists.")];
                }
                add_session_to_group(state, session, name.clone());
                state.shape_revision += 1;
                state.cursor = Some(Row::Session(session));
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    notify(NoticeLevel::Success, format!("Added chat to {name}.")),
                ];
            }
            if let Some(group_text) = tag.strip_prefix("group-rename:") {
                let Ok(group) = group_text.parse::<u64>() else {
                    return Vec::new();
                };
                let Some(old) = group_name(state, group).map(str::to_owned) else {
                    return vec![notify(
                        NoticeLevel::Info,
                        "That chat group no longer exists.",
                    )];
                };
                let Some(new) = normalize_group_name(&value) else {
                    return vec![notify(
                        NoticeLevel::Warning,
                        "Enter a non-empty group name of at most 60 characters.",
                    )];
                };
                return match rename_group(state, &old, new.clone()) {
                    Ok(true) => {
                        state.shape_revision += 1;
                        state.cursor = Some(Row::Group(group_row_id(&new)));
                        vec![
                            Action::Effect(Effect::SavePrefs),
                            notify(NoticeLevel::Success, format!("Renamed group to {new}.")),
                        ]
                    }
                    Ok(false) => vec![notify(NoticeLevel::Info, "Group name unchanged.")],
                    Err(message) => vec![notify(NoticeLevel::Warning, message)],
                };
            }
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
            if let Some(project) = tag
                .strip_prefix("project-icon:")
                .and_then(|value| value.parse::<ProjectId>().ok())
            {
                return set_project_icon(state, cx, project, &value);
            }
            if let Some(project) = tag
                .strip_prefix("project-color:")
                .and_then(|value| value.parse::<ProjectId>().ok())
            {
                return set_project_color(state, cx, project, &value);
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
                session_group(state, session)
                    .map(|name| Row::Group(group_row_id(name)))
                    .filter(|row| rows.contains(row))
                    .or_else(|| {
                        cx.model
                            .session(session)
                            .map(|meta| Row::Project(meta.project))
                    })
            });
        }
        Msg::Key(key) => match key.code {
            KeyCode::Up if key.modifiers == KeyModifiers::ALT => match rows.get(selected) {
                Some(Row::Session(session)) => {
                    return vec![cmd("sidebar.moveSessionUp", session)];
                }
                Some(Row::Group(group)) => {
                    return vec![cmd("sidebar.moveGroupUp", group)];
                }
                _ => {
                    if let Some(project) = selected_project(&rows, selected, cx.model) {
                        return vec![cmd("sidebar.moveProjectUp", project)];
                    }
                }
            },
            KeyCode::Down if key.modifiers == KeyModifiers::ALT => match rows.get(selected) {
                Some(Row::Session(session)) => {
                    return vec![cmd("sidebar.moveSessionDown", session)];
                }
                Some(Row::Group(group)) => {
                    return vec![cmd("sidebar.moveGroupDown", group)];
                }
                _ => {
                    if let Some(project) = selected_project(&rows, selected, cx.model) {
                        return vec![cmd("sidebar.moveProjectDown", project)];
                    }
                }
            },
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
                if let Some(Row::Group(group)) = rows.get(selected) {
                    let collapsed = group_name(state, *group)
                        .is_some_and(|name| state.collapsed_groups.contains(name));
                    if collapsed == (key.code == KeyCode::Right) {
                        return vec![cmd("sidebar.toggleGroup", group)];
                    }
                    return Vec::new();
                }
                if let Some(Row::Session(session)) = rows.get(selected)
                    && let Some(name) = session_group(state, *session)
                {
                    let group = group_row_id(name);
                    let collapsed = state.collapsed_groups.contains(name);
                    state.cursor = Some(Row::Group(group));
                    if !filtering_active(state) && collapsed == (key.code == KeyCode::Right) {
                        return vec![cmd("sidebar.toggleGroup", group)];
                    }
                    return Vec::new();
                }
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
            Row::Group(group) => {
                if let Some(name) = group_name(state, group) {
                    let caret = if !filtering_active(state) && state.collapsed_groups.contains(name)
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
                    buf.set_stringn(area.x + 2, y, "◆", 1, style.fg(theme.color(Role::Accent)));
                    buf.set_stringn(
                        area.x + 4,
                        y,
                        name,
                        width.saturating_sub(7),
                        style.fg(theme.color(Role::SidebarHeading)),
                    );
                    let count = visible_group_member_metas(state, cx.model, name).len();
                    let status = collapsed_group_mark(state, cx.model, name);
                    if tree.width > 12 {
                        if let Some((mark, role)) = status {
                            buf.set_stringn(
                                plus_column(tree),
                                y,
                                mark.to_string(),
                                1,
                                style.fg(theme.color(role)),
                            );
                        } else {
                            buf.set_stringn(
                                plus_column(tree),
                                y,
                                count.to_string(),
                                2,
                                style.fg(theme.color(Role::TextFaint)),
                            );
                        }
                    }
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
                    let appearance = project_appearance(state, project);
                    let heading_color = appearance
                        .and_then(|appearance| appearance.color)
                        .map(|color| theme.color(project_color_role(color)))
                        .unwrap_or_else(|| theme.color(Role::SidebarHeading));
                    let mut name_x = if status.is_some() {
                        area.x + 4
                    } else {
                        area.x + 3
                    };
                    let mut reserved = if status.is_some() { 7 } else { 6 };
                    if let Some(icon) = appearance.and_then(|appearance| appearance.icon.as_deref())
                    {
                        let icon_width = UnicodeWidthStr::width(icon).clamp(1, 2);
                        buf.set_stringn(name_x, y, icon, icon_width, style.fg(heading_color));
                        name_x = name_x.saturating_add(icon_width as u16 + 1);
                        reserved += icon_width + 1;
                    }
                    buf.set_stringn(
                        name_x,
                        y,
                        &project.name,
                        width.saturating_sub(reserved),
                        style.fg(heading_color),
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
        INITIAL_SESSIONS, Row, collapsed_group_mark, collapsed_project_mark, move_session_order,
        project_icon_valid, rows, sessions_in_order, snooze, sort_sessions_by_activity,
    };
    #[cfg(target_os = "macos")]
    use super::{project_pref_contains, remove_project_pref};
    use crate::app::{Action, Effect, Focus, update};
    use crate::commands::Command;
    use crate::testing::{booted, press, render, type_text};
    use crate::theme::Role;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

    fn visible_row_sessions(state: &crate::app::AppState) -> Vec<hl_core::SessionId> {
        rows(&state.sidebar, &state.model)
            .iter()
            .filter_map(|row| match row {
                Row::Session(session) => Some(*session),
                _ => None,
            })
            .collect()
    }

    fn visible_project_session_titles(
        state: &crate::app::AppState,
        project_name: &str,
    ) -> Vec<String> {
        let project = state
            .model
            .projects()
            .find(|project| project.name == project_name)
            .expect("fixture project")
            .id;
        let mut capture = false;
        rows(&state.sidebar, &state.model)
            .iter()
            .filter_map(|row| match row {
                Row::Project(id) => {
                    capture = *id == project;
                    None
                }
                Row::Session(session) if capture => {
                    Some(state.model.session(*session).unwrap().title.clone())
                }
                _ => None,
            })
            .collect()
    }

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
        for _ in 0..12 {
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
        let session = state.model.active_session().unwrap().id;
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::SessionBound {
                session,
                native_id: "native-1".into(),
                resume_session: session,
            }),
        );
        update(&mut state, mouse(MouseButton::Right, 3));
        assert!(render(&state).contains("Copy open command"));
        for _ in 0..13 {
            press(&mut state, "down");
        }
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::CopyText(format!("hyperlattice open {session}"))]
        );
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
    fn project_icons_and_colors_are_saved_and_rendered() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .active_session()
            .expect("an active session")
            .project;

        type_text(&mut state, "/project-icon AB");
        press(&mut state, "enter");
        type_text(&mut state, "/project-color cyan");
        press(&mut state, "enter");

        let prefs = state.prefs();
        let appearance = prefs
            .project_appearances
            .get(&project)
            .expect("project appearance is saved");
        assert_eq!(appearance.icon.as_deref(), Some("AB"));
        assert_eq!(appearance.color, Some(crate::prefs::ProjectTint::Cyan));

        press(&mut state, "ctrl+b");
        assert!(render(&state).contains("AB hyperlattice"));

        type_text(&mut state, "/project-color clear");
        press(&mut state, "enter");
        type_text(&mut state, "/project-icon clear");
        press(&mut state, "enter");
        assert!(!state.prefs().project_appearances.contains_key(&project));
    }

    #[test]
    fn targeted_project_appearance_commands_use_the_originating_chat() {
        let mut state = booted(100, 30);
        let active_project = state
            .model
            .active_session()
            .expect("an active session")
            .project;
        let origin = state
            .model
            .sessions()
            .find(|session| session.project != active_project)
            .expect("a session in another project")
            .clone();

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.projectIcon", "zz").for_session(origin.id)),
        );

        let prefs = state.prefs();
        assert_eq!(
            prefs
                .project_appearances
                .get(&origin.project)
                .and_then(|appearance| appearance.icon.as_deref()),
            Some("zz")
        );
        assert!(!prefs.project_appearances.contains_key(&active_project));
    }

    #[test]
    fn untargeted_project_appearance_commands_use_the_highlighted_project() {
        let mut state = booted(100, 30);
        let active_project = state
            .model
            .active_session()
            .expect("an active session")
            .project;
        let highlighted = state
            .model
            .projects_newest_first()
            .iter()
            .map(|project| project.id)
            .find(|project| *project != active_project)
            .expect("another project");
        state.sidebar.cursor = Some(Row::Project(highlighted));

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.projectColor", "cyan")),
        );

        let prefs = state.prefs();
        assert_eq!(
            prefs
                .project_appearances
                .get(&highlighted)
                .and_then(|appearance| appearance.color),
            Some(crate::prefs::ProjectTint::Cyan)
        );
        assert!(!prefs.project_appearances.contains_key(&active_project));
    }

    #[test]
    fn slash_project_appearance_commands_use_the_composer_chat_over_the_highlight() {
        let mut state = booted(100, 30);
        let active_project = state
            .model
            .active_session()
            .expect("an active session")
            .project;
        let highlighted = state
            .model
            .projects_newest_first()
            .iter()
            .map(|project| project.id)
            .find(|project| *project != active_project)
            .expect("another project");
        state.sidebar.cursor = Some(Row::Project(highlighted));

        type_text(&mut state, "/project-color cyan");
        press(&mut state, "enter");

        let prefs = state.prefs();
        assert_eq!(
            prefs
                .project_appearances
                .get(&active_project)
                .and_then(|appearance| appearance.color),
            Some(crate::prefs::ProjectTint::Cyan)
        );
        assert!(!prefs.project_appearances.contains_key(&highlighted));
    }

    #[test]
    fn hidden_highlighted_projects_do_not_receive_palette_appearance_changes() {
        let mut state = booted(100, 30);
        let active_project = state
            .model
            .active_session()
            .expect("an active session")
            .project;
        let highlighted = state
            .model
            .projects_newest_first()
            .iter()
            .map(|project| project.id)
            .find(|project| *project != active_project)
            .expect("another project");
        state.sidebar.cursor = Some(Row::Project(highlighted));
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.archiveProject",
                highlighted.to_string(),
            )),
        );
        let first_visible = rows(&state.sidebar, &state.model)
            .first()
            .copied()
            .expect("a visible row");
        let expected = match first_visible {
            Row::Project(project) | Row::More(project) => project,
            Row::Session(session) => state.model.session(session).unwrap().project,
            Row::Account(_) | Row::Group(_) => panic!("first row should identify a project"),
        };

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.projectColor", "cyan")),
        );

        let prefs = state.prefs();
        assert!(!prefs.project_appearances.contains_key(&highlighted));
        assert_eq!(
            prefs
                .project_appearances
                .get(&expected)
                .and_then(|appearance| appearance.color),
            Some(crate::prefs::ProjectTint::Cyan)
        );
    }

    #[test]
    fn project_color_notices_use_the_canonical_tint_name() {
        let mut state = booted(100, 30);

        type_text(&mut state, "/project-color purple");
        press(&mut state, "enter");

        assert!(render(&state).contains("to violet"));
    }

    #[test]
    fn project_icons_must_fit_the_sidebar_columns() {
        assert!(project_icon_valid("AB"));
        assert!(project_icon_valid("🚀"));
        assert!(!project_icon_valid("🚀🔥"));
        assert!(!project_icon_valid("日本"));
        assert!(!project_icon_valid("a🚀"));
        assert!(!project_icon_valid("\u{200b}"));
        assert!(!project_icon_valid("\u{7f}"));
    }

    #[test]
    fn project_icon_input_is_limited_to_one_or_two_graphemes() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .active_session()
            .expect("an active session")
            .project;

        type_text(&mut state, "/project-icon abc");
        press(&mut state, "enter");
        assert!(!state.prefs().project_appearances.contains_key(&project));
        assert!(render(&state).contains("one or two display columns"));
    }
    #[test]
    fn manual_project_order_is_deduped_and_preserved_for_rediscovered_projects() {
        let mut state = booted(100, 30);
        let projects: Vec<_> = state
            .model
            .projects()
            .map(|project| (project.id, project.clone()))
            .collect();
        assert!(projects.len() >= 2);
        let prefs = crate::prefs::Prefs {
            project_order: vec![projects[0].0, projects[1].0, projects[0].0],
            ..crate::prefs::Prefs::default()
        };
        crate::sidebar::apply_prefs(&mut state.sidebar, &prefs);
        assert_eq!(
            state.prefs().project_order,
            vec![projects[0].0, projects[1].0]
        );

        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::ProjectRemoved(projects[0].0)),
        );
        assert_eq!(
            state.prefs().project_order,
            vec![projects[0].0, projects[1].0]
        );
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::ProjectUpserted(projects[0].1.clone())),
        );
        assert_eq!(
            state.prefs().project_order,
            vec![projects[0].0, projects[1].0]
        );
    }

    #[test]
    fn manual_project_order_moves_persists_and_resets() {
        let mut state = booted(100, 30);
        let project_rows = |state: &crate::app::AppState| {
            rows(&state.sidebar, &state.model)
                .iter()
                .filter_map(|row| match row {
                    Row::Project(project) => Some((
                        *project,
                        state.model.project(*project).unwrap().name.clone(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let initial = project_rows(&state);
        assert!(initial.len() >= 2);
        let first = initial[0].0;

        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveProjectDown",
                first.to_string(),
            )),
        );

        let moved = project_rows(&state);
        assert_eq!(moved[0].1, initial[1].1);
        assert_eq!(moved[1].1, initial[0].1);
        let prefs = state.prefs();
        let first_position = prefs
            .project_order
            .iter()
            .position(|project| *project == initial[0].0)
            .unwrap();
        let second_position = prefs
            .project_order
            .iter()
            .position(|project| *project == initial[1].0)
            .unwrap();
        assert!(second_position < first_position);

        update(
            &mut state,
            Action::Command(Command::new("sidebar.resetProjectOrder")),
        );
        let reset = project_rows(&state);
        assert_eq!(
            reset.iter().map(|(_, name)| name).collect::<Vec<_>>(),
            initial.iter().map(|(_, name)| name).collect::<Vec<_>>()
        );
        assert!(state.prefs().project_order.is_empty());
    }

    #[test]
    fn manual_session_order_moves_persists_and_resets() {
        let mut state = booted(100, 30);
        let initial = visible_project_session_titles(&state, "website");
        assert!(initial.len() >= 2);
        let first = state
            .model
            .sessions()
            .find(|session| session.title == initial[0])
            .unwrap()
            .id;
        let second = state
            .model
            .sessions()
            .find(|session| session.title == initial[1])
            .unwrap()
            .id;

        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveSessionDown",
                first.to_string(),
            )),
        );

        let moved = visible_project_session_titles(&state, "website");
        assert_eq!(moved[0], initial[1]);
        assert_eq!(moved[1], initial[0]);
        let prefs = state.prefs();
        let first_position = prefs
            .session_order
            .iter()
            .position(|session| *session == first)
            .unwrap();
        let second_position = prefs
            .session_order
            .iter()
            .position(|session| *session == second)
            .unwrap();
        assert!(second_position < first_position);

        update(
            &mut state,
            Action::Command(Command::new("sidebar.resetSessionOrder")),
        );
        assert_eq!(visible_project_session_titles(&state, "website"), initial);
        assert!(state.prefs().session_order.is_empty());
    }

    #[test]
    fn alt_arrows_move_the_selected_session() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        update(&mut state, Action::Focus(Focus::Sidebar));
        let initial = visible_project_session_titles(&state, "website");
        let first = state
            .model
            .sessions()
            .find(|session| session.title == initial[0])
            .unwrap()
            .id;
        state.sidebar.cursor = Some(Row::Session(first));
        press(&mut state, "alt+down");
        let moved = visible_project_session_titles(&state, "website");
        assert_eq!(moved[0], initial[1]);
        assert_eq!(moved[1], initial[0]);
        assert_eq!(state.sidebar.cursor, Some(Row::Session(first)));
        press(&mut state, "alt+up");
        assert_eq!(visible_project_session_titles(&state, "website"), initial);
    }

    #[test]
    fn manual_session_order_applies_within_account_groups() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        assert!(state.prefs().sidebar_by_account);
        let initial = visible_row_sessions(&state);
        let pair = initial
            .windows(2)
            .find(|pair| {
                let first = state.model.session(pair[0]).unwrap();
                let second = state.model.session(pair[1]).unwrap();
                first.account == second.account
            })
            .expect("fixture has adjacent chats in one account")
            .to_vec();

        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveSessionDown",
                pair[0].to_string(),
            )),
        );

        let moved = visible_row_sessions(&state);
        let first = moved
            .iter()
            .position(|session| *session == pair[0])
            .unwrap();
        let second = moved
            .iter()
            .position(|session| *session == pair[1])
            .unwrap();
        assert!(second < first);
    }

    #[test]
    fn first_session_move_swaps_adjacent_chats_with_equal_timestamps() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let timestamp = state.model.sessions().next().unwrap().updated_at;
        for session in state.model.sessions_mut() {
            if session.project == project {
                session.updated_at = timestamp;
            }
        }
        state.sidebar.shape_revision += 1;
        let before = visible_project_session_titles(&state, "website");
        let first = state
            .model
            .sessions()
            .find(|session| session.title == before[0])
            .unwrap()
            .id;
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveSessionDown",
                first.to_string(),
            )),
        );
        let after = visible_project_session_titles(&state, "website");
        assert_eq!(after[0], before[1]);
        assert_eq!(after[1], before[0]);
    }

    #[test]
    fn first_account_move_swaps_adjacent_chats_with_equal_timestamps() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let initial = visible_row_sessions(&state);
        let pair = initial
            .windows(2)
            .find(|pair| {
                let first = state.model.session(pair[0]).unwrap();
                let second = state.model.session(pair[1]).unwrap();
                first.account == second.account
            })
            .expect("fixture has adjacent chats in one account")
            .to_vec();
        let timestamp = state.model.session(pair[0]).unwrap().updated_at;
        for session in state.model.sessions_mut() {
            if pair.contains(&session.id) {
                session.updated_at = timestamp;
            }
        }
        state.sidebar.shape_revision += 1;
        let before = visible_row_sessions(&state);
        let navigation = sessions_in_order(&state.sidebar, &state.model);
        assert_eq!(
            before.iter().position(|id| *id == pair[0]),
            navigation.iter().position(|id| *id == pair[0])
        );
        assert_eq!(
            before.iter().position(|id| *id == pair[1]),
            navigation.iter().position(|id| *id == pair[1])
        );
        let first_position = before.iter().position(|id| *id == pair[0]).unwrap();
        let second_position = before.iter().position(|id| *id == pair[1]).unwrap();
        let (moving, other) = if first_position < second_position {
            (pair[0], pair[1])
        } else {
            (pair[1], pair[0])
        };
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveSessionDown",
                moving.to_string(),
            )),
        );
        let after = visible_row_sessions(&state);
        assert!(
            after.iter().position(|id| *id == other).unwrap()
                < after.iter().position(|id| *id == moving).unwrap()
        );
    }

    #[test]
    fn first_session_move_ranks_every_existing_session_in_activity_order() {
        let mut state = booted(100, 30);
        let initial = visible_project_session_titles(&state, "website");
        let first = state
            .model
            .sessions()
            .find(|session| session.title == initial[0])
            .unwrap()
            .id;
        let second = state
            .model
            .sessions()
            .find(|session| session.title == initial[1])
            .unwrap()
            .id;
        let filtered_rows = vec![Row::Session(first), Row::Session(second)];
        move_session_order(
            &mut state.sidebar,
            &state.model,
            &filtered_rows,
            first,
            true,
        )
        .expect("move succeeds");
        let ranked: std::collections::HashSet<_> =
            state.sidebar.session_order.iter().copied().collect();
        assert!(
            state
                .model
                .sessions()
                .all(|session| ranked.contains(&session.id)),
            "first move must not leave existing hidden chats unranked"
        );
    }

    #[test]
    fn account_moves_preserve_activity_order_for_untouched_sessions() {
        let mut state = booted(100, 30);
        update(&mut state, Action::Command(Command::new("sidebar.group")));
        let initial = visible_row_sessions(&state);
        let pair = initial
            .windows(2)
            .find(|pair| {
                let first = state.model.session(pair[0]).unwrap();
                let second = state.model.session(pair[1]).unwrap();
                first.account == second.account
            })
            .expect("fixture has adjacent chats in one account")
            .to_vec();
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveSessionDown",
                pair[0].to_string(),
            )),
        );
        let expected: Vec<_> = state
            .model
            .sessions()
            .filter(|session| !pair.contains(&session.id))
            .collect();
        let mut expected: Vec<_> = expected.into_iter().enumerate().collect();
        expected.sort_by(|(a_index, a), (b_index, b)| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a_index.cmp(b_index))
        });
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(_, session)| session.id)
            .collect();
        let actual: Vec<_> = state
            .sidebar
            .session_order
            .iter()
            .copied()
            .filter(|session| !pair.contains(session))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn filtered_move_with_partial_order_preserves_untouched_activity_order() {
        let mut state = booted(100, 30);
        let moving = state
            .model
            .sessions()
            .find(|session| session.title == "deploy-preview")
            .unwrap()
            .id;
        let seeded = state
            .model
            .sessions()
            .find(|session| session.title == "landing-copy")
            .unwrap()
            .id;
        let neighbor = state
            .model
            .sessions()
            .find(|session| session.title == "pricing-table")
            .unwrap()
            .id;
        state.sidebar.session_order = vec![moving, seeded];
        let filtered_rows = vec![Row::Session(moving), Row::Session(neighbor)];
        move_session_order(
            &mut state.sidebar,
            &state.model,
            &filtered_rows,
            moving,
            true,
        )
        .expect("move succeeds");

        let project = state.model.session(moving).unwrap().project;
        let mut activity: Vec<_> = state
            .model
            .sessions()
            .enumerate()
            .filter(|(_, session)| session.project == project)
            .collect();
        sort_sessions_by_activity(&mut activity);
        let expected: Vec<_> = activity
            .into_iter()
            .map(|(_, session)| session.id)
            .filter(|session| ![moving, neighbor].contains(session))
            .collect();
        let actual: Vec<_> = state
            .sidebar
            .session_order
            .iter()
            .copied()
            .filter(|session| ![moving, neighbor].contains(session))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn pinned_sessions_cannot_move_across_the_pinned_boundary() {
        let mut state = booted(100, 30);
        let initial = visible_project_session_titles(&state, "website");
        let first = state
            .model
            .sessions()
            .find(|session| session.title == initial[0])
            .unwrap()
            .id;
        state.sidebar.pinned.insert(first);
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveSessionDown",
                first.to_string(),
            )),
        );
        assert_eq!(visible_project_session_titles(&state, "website"), initial);
        assert!(state.prefs().session_order.is_empty());
    }

    #[test]
    fn chat_groups_render_once_collapse_and_order_cross_project_sessions() {
        let mut state = booted(100, 30);
        let fix = state
            .model
            .sessions()
            .find(|session| session.title == "fix-auth-bug")
            .unwrap()
            .id;
        let deploy = state
            .model
            .sessions()
            .find(|session| session.title == "deploy-preview")
            .unwrap()
            .id;
        assert_ne!(
            state.model.session(fix).unwrap().project,
            state.model.session(deploy).unwrap().project
        );
        super::add_session_to_group(&mut state.sidebar, fix, "release".to_string());
        super::add_session_to_group(&mut state.sidebar, deploy, "release".to_string());
        state.sidebar.shape_revision += 1;

        let group = Row::Group(super::group_row_id("release"));
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible.iter().filter(|row| **row == group).count(), 1);
        assert_eq!(
            visible
                .iter()
                .filter(|row| **row == Row::Session(fix))
                .count(),
            1
        );
        assert_eq!(
            visible
                .iter()
                .filter(|row| **row == Row::Session(deploy))
                .count(),
            1
        );
        assert_eq!(visible.first(), Some(&group));
        state.sidebar.by_account = true;
        state.sidebar.shape_revision += 1;
        let account_rows = rows(&state.sidebar, &state.model);
        assert_eq!(account_rows.first(), Some(&group));
        assert_eq!(
            account_rows
                .iter()
                .filter(|row| **row == Row::Session(fix))
                .count(),
            1
        );
        state.sidebar.by_account = false;
        state.sidebar.shape_revision += 1;
        let ordered = sessions_in_order(&state.sidebar, &state.model);
        assert_eq!(ordered[0], fix);
        assert_eq!(ordered[1], deploy);

        state.sidebar.collapsed_groups.insert("release".to_string());
        state.sidebar.shape_revision += 1;
        let visible = rows(&state.sidebar, &state.model);
        assert!(visible.contains(&group));
        assert!(!visible.contains(&Row::Session(fix)));
        assert!(!visible.contains(&Row::Session(deploy)));

        let mut prefs = crate::prefs::Prefs::default();
        crate::sidebar::write_prefs(&state.sidebar, &mut prefs);
        assert_eq!(
            prefs.session_groups.get("release"),
            Some(&vec![fix, deploy])
        );
        assert_eq!(prefs.collapsed_session_groups, vec!["release"]);
    }

    #[test]
    fn chat_group_picker_workflow_adds_collapses_renames_and_ungroups() {
        let mut state = booted(120, 30);
        press(&mut state, "ctrl+b");
        let active = state.model.active.unwrap();
        let other = state
            .model
            .sessions()
            .find(|session| session.title == "deploy-preview")
            .unwrap()
            .id;

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.addToGroup", active.to_string())),
        );
        assert!(render(&state).contains("New chat group"));
        type_text(&mut state, "release");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(
            state.prefs().session_groups.get("release"),
            Some(&vec![active])
        );

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.addToGroup", other.to_string())),
        );
        assert!(render(&state).contains("Add chat to group"));
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert_eq!(
            state.prefs().session_groups.get("release"),
            Some(&vec![active, other])
        );
        let screen = render(&state);
        assert!(screen.contains("release"), "{screen}");
        assert!(screen.contains("deploy-preview"), "{screen}");

        let group = super::group_row_id("release");
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.toggleGroup", group.to_string())),
            ),
            vec![Effect::SavePrefs]
        );
        assert!(!render(&state).contains("deploy-preview"));
        assert_eq!(state.prefs().collapsed_session_groups, vec!["release"]);

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.renameGroup", group.to_string())),
        );
        press(&mut state, "ctrl+u");
        type_text(&mut state, "launch");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.prefs().session_groups.contains_key("launch"));
        assert!(!state.prefs().session_groups.contains_key("release"));
        assert_eq!(state.prefs().collapsed_session_groups, vec!["launch"]);

        let renamed = super::group_row_id("launch");
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg(
                    "sidebar.toggleGroup",
                    renamed.to_string()
                )),
            ),
            vec![Effect::SavePrefs]
        );
        assert!(render(&state).contains("deploy-preview"));
        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::with_arg("sidebar.ungroup", renamed.to_string())),
            ),
            vec![Effect::SavePrefs]
        );
        assert!(state.prefs().session_groups.is_empty());
    }

    #[test]
    fn left_arrow_on_a_grouped_chat_collapses_its_group() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let session = state
            .model
            .sessions()
            .find(|session| session.title == "fix-auth-bug")
            .unwrap()
            .id;
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());
        state.sidebar.shape_revision += 1;
        state.sidebar.cursor = Some(Row::Session(session));

        state.focus = crate::app::Focus::Sidebar;
        update(
            &mut state,
            Action::Sidebar(super::Msg::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE,
            ))),
        );

        let group = super::group_row_id("release");
        assert_eq!(state.sidebar.cursor, Some(Row::Group(group)));
        assert_eq!(state.prefs().collapsed_session_groups, vec!["release"]);
        assert!(state.prefs().collapsed_projects.is_empty());
    }

    #[test]
    fn filtered_chat_groups_do_not_toggle_hidden_collapse_state() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());
        state.sidebar.filter = "release".into();
        let group = super::group_row_id("release");

        let effects = update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.toggleGroup", group.to_string())),
        );

        assert!(effects.is_empty());
        assert!(state.sidebar.collapsed_groups.is_empty());
    }

    #[test]
    fn chat_group_membership_is_singleton_and_preferences_are_normalized() {
        let mut state = booted(100, 30);
        let sessions: Vec<_> = state.model.sessions().map(|session| session.id).collect();
        super::add_session_to_group(&mut state.sidebar, sessions[0], "one".to_string());
        super::add_session_to_group(&mut state.sidebar, sessions[0], "two".to_string());
        assert!(
            !super::group_member_metas(&state.sidebar, &state.model, "one")
                .iter()
                .any(|session| session.id == sessions[0])
        );
        assert!(
            super::group_member_metas(&state.sidebar, &state.model, "two")
                .iter()
                .any(|session| session.id == sessions[0])
        );

        let prefs = crate::prefs::Prefs {
            session_groups: std::collections::BTreeMap::from([
                (
                    "  release   push  ".to_string(),
                    vec![sessions[0], sessions[0]],
                ),
                ("other".to_string(), vec![sessions[0], sessions[1]]),
                ("".to_string(), vec![sessions[2]]),
            ]),
            session_group_order: vec![
                " release   push ".into(),
                "missing".into(),
                "release push".into(),
            ],
            collapsed_session_groups: vec!["release push".into(), "missing".into()],
            ..crate::prefs::Prefs::default()
        };
        crate::sidebar::apply_prefs(&mut state.sidebar, &prefs);
        assert_eq!(state.sidebar.session_group_order, vec!["release push"]);
        assert_eq!(
            state.sidebar.session_groups.get("release push"),
            Some(&vec![sessions[0]])
        );
        assert_eq!(
            state.sidebar.session_groups.get("other"),
            Some(&vec![sessions[1]])
        );
        assert!(!state.sidebar.session_groups.contains_key(""));
        assert_eq!(
            state.sidebar.collapsed_groups.iter().collect::<Vec<_>>(),
            vec!["release push"]
        );
        assert!(super::normalize_group_name("bad\u{1b}[31m").is_none());
    }

    #[test]
    fn chat_group_preferences_use_bound_resume_session_ids() {
        let live = hl_core::SessionId::from_u128(0x1111);
        let resume = hl_core::SessionId::from_u128(0x2222);
        let mut sidebar = crate::sidebar::State {
            session_groups: std::collections::BTreeMap::from([("release".to_string(), vec![live])]),
            ..crate::sidebar::State::default()
        };

        crate::sidebar::note_session_resume(&mut sidebar, live, resume);
        let mut prefs = crate::prefs::Prefs::default();
        crate::sidebar::write_prefs(&sidebar, &mut prefs);

        assert_eq!(prefs.session_groups.get("release"), Some(&vec![resume]));
        assert_eq!(prefs.session_resume_ids.get(&live), Some(&resume));
    }

    #[test]
    fn saved_group_aliases_match_live_daemon_sessions() {
        let mut state = booted(100, 30);
        let live = state.model.sessions().next().unwrap().id;
        let resume = hl_core::SessionId::from_u128(0x3333);
        let prefs = crate::prefs::Prefs {
            session_groups: std::collections::BTreeMap::from([(
                "release".to_string(),
                vec![resume],
            )]),
            session_resume_ids: std::collections::BTreeMap::from([(live, resume)]),
            ..crate::prefs::Prefs::default()
        };

        crate::sidebar::apply_prefs(&mut state.sidebar, &prefs);

        assert!(crate::sidebar::session_in_group(&state.sidebar, live));
        assert_eq!(
            super::group_member_metas(&state.sidebar, &state.model, "release")
                .iter()
                .map(|session| session.id)
                .collect::<Vec<_>>(),
            vec![live]
        );
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible[0], Row::Group(super::group_row_id("release")));
        assert_eq!(visible[1], Row::Session(live));
        assert_eq!(
            visible
                .iter()
                .filter(|row| **row == Row::Session(live))
                .count(),
            1
        );
    }

    #[test]
    fn an_archived_group_member_yields_to_its_active_handoff_alias() {
        let mut state = booted(100, 30);
        let source = state.model.sessions().next().unwrap().clone();
        let resume = hl_core::SessionId::from_u128(0x8888);
        let imported = hl_core::SessionId::from_u128(0x9999);
        let mut original = source.clone();
        original.id = resume;
        original.archived = true;
        let mut handoff = source;
        handoff.id = imported;
        handoff.title = "imported handoff".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(original));
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(handoff));
        state
            .sidebar
            .session_groups
            .insert("release".to_string(), vec![resume]);
        state.sidebar.resume_sessions.insert(imported, resume);

        assert_eq!(
            super::visible_group_member_metas(&state.sidebar, &state.model, "release")
                .iter()
                .map(|session| session.id)
                .collect::<Vec<_>>(),
            vec![imported]
        );
        assert!(rows(&state.sidebar, &state.model).contains(&Row::Session(imported)));
    }

    #[test]
    fn unarchiving_a_grouped_handoff_source_splits_it_from_the_active_handoff() {
        let mut state = booted(100, 30);
        let source = state.model.sessions().next().unwrap().clone();
        let resume = hl_core::SessionId::from_u128(0x8888);
        let imported = hl_core::SessionId::from_u128(0x9999);
        let mut original = source.clone();
        original.id = resume;
        original.archived = true;
        let mut handoff = source;
        handoff.id = imported;
        handoff.title = "imported handoff".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(original.clone()));
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(handoff));
        state
            .sidebar
            .session_groups
            .insert("release".to_string(), vec![resume]);
        state.sidebar.resume_sessions.insert(imported, resume);
        original.archived = false;
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(original));

        assert!(super::split_active_session_aliases(
            &mut state.sidebar,
            &state.model
        ));
        assert!(!state.sidebar.resume_sessions.contains_key(&imported));
        assert_eq!(
            super::visible_group_member_metas(&state.sidebar, &state.model, "release")
                .iter()
                .map(|session| session.id)
                .collect::<Vec<_>>(),
            vec![resume]
        );
        assert!(super::session_group(&state.sidebar, imported).is_none());
        let visible = rows(&state.sidebar, &state.model);
        for session in [resume, imported] {
            assert_eq!(
                visible
                    .iter()
                    .filter(|row| **row == Row::Session(session))
                    .count(),
                1
            );
        }
        assert!(!super::remove_session_from_groups(
            &mut state.sidebar,
            imported
        ));
        assert!(state.sidebar.session_groups.contains_key("release"));
        assert!(super::remove_session_from_groups(
            &mut state.sidebar,
            resume
        ));
        assert!(state.sidebar.session_groups.is_empty());
    }

    #[test]
    fn split_handoff_aliases_ignore_repeated_bindings_when_saving_groups() {
        let mut state = booted(100, 30);
        let source = state.model.sessions().next().unwrap().clone();
        let resume = hl_core::SessionId::from_u128(0x8888);
        let imported = hl_core::SessionId::from_u128(0x9999);
        let mut original = source.clone();
        original.id = resume;
        original.archived = true;
        let mut handoff = source;
        handoff.id = imported;
        handoff.title = "imported handoff".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(original.clone()));
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(handoff));
        state
            .sidebar
            .session_groups
            .insert("release".to_string(), vec![resume]);
        state
            .sidebar
            .session_groups
            .insert("handoff".to_string(), vec![imported]);
        state.sidebar.resume_sessions.insert(imported, resume);
        original.archived = false;
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(original));

        assert!(super::split_active_session_aliases(
            &mut state.sidebar,
            &state.model
        ));
        assert!(!super::note_session_resume(
            &mut state.sidebar,
            imported,
            resume
        ));
        let mut prefs = crate::prefs::Prefs::default();
        super::write_prefs(&state.sidebar, &mut prefs);

        assert_eq!(prefs.session_groups.get("release"), Some(&vec![resume]));
        assert_eq!(prefs.session_groups.get("handoff"), Some(&vec![imported]));
        assert!(!prefs.session_resume_ids.contains_key(&imported));
        assert_eq!(prefs.session_split_resume_ids.get(&imported), Some(&resume));

        let mut reloaded = crate::sidebar::State::default();
        super::apply_prefs(&mut reloaded, &prefs);
        assert!(!reloaded.resume_sessions.contains_key(&imported));
        assert_eq!(reloaded.split_resume_sessions.get(&imported), Some(&resume));
    }

    #[test]
    fn reloading_preferences_preserves_live_bindings_until_a_chat_is_grouped() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        let resume = hl_core::SessionId::from_u128(0x7777);
        crate::sidebar::note_session_resume(&mut state.sidebar, session, resume);
        let prefs = state.prefs();
        assert!(prefs.session_resume_ids.is_empty());

        crate::sidebar::apply_prefs(&mut state.sidebar, &prefs);
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());

        assert_eq!(
            state.prefs().session_groups.get("release"),
            Some(&vec![resume])
        );
        assert_eq!(
            state.prefs().session_resume_ids.get(&session),
            Some(&resume)
        );
    }

    #[test]
    fn rebinding_a_grouped_chat_moves_its_saved_membership_to_the_new_resume_id() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        let old_resume = hl_core::SessionId::from_u128(0x5555);
        let new_resume = hl_core::SessionId::from_u128(0x6666);
        crate::sidebar::note_session_resume(&mut state.sidebar, session, old_resume);
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());
        let prefs = state.prefs();
        crate::sidebar::apply_prefs(&mut state.sidebar, &prefs);
        assert_eq!(
            state.sidebar.session_groups.get("release"),
            Some(&vec![old_resume])
        );

        assert!(crate::sidebar::note_session_resume(
            &mut state.sidebar,
            session,
            new_resume
        ));

        assert!(crate::sidebar::session_in_group(&state.sidebar, session));
        assert_eq!(
            state.sidebar.session_groups.get("release"),
            Some(&vec![new_resume])
        );
        assert_eq!(
            state.prefs().session_groups.get("release"),
            Some(&vec![new_resume])
        );
    }

    #[test]
    fn binding_a_grouped_chat_saves_its_resume_alias() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        let resume = hl_core::SessionId::from_u128(0x4444);
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());

        let effects = update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::SessionBound {
                session,
                native_id: "native".into(),
                resume_session: resume,
            }),
        );

        assert!(effects.contains(&Effect::SavePrefs));
        assert_eq!(
            state.prefs().session_resume_ids.get(&session),
            Some(&resume)
        );
        assert_eq!(
            state.prefs().session_groups.get("release"),
            Some(&vec![resume])
        );
    }

    #[test]
    fn chats_can_move_within_a_cross_project_group() {
        let mut state = booted(100, 30);
        let fix = state
            .model
            .sessions()
            .find(|session| session.title == "fix-auth-bug")
            .unwrap()
            .id;
        let deploy = state
            .model
            .sessions()
            .find(|session| session.title == "deploy-preview")
            .unwrap()
            .id;
        super::add_session_to_group(&mut state.sidebar, fix, "release".to_string());
        super::add_session_to_group(&mut state.sidebar, deploy, "release".to_string());
        state.sidebar.shape_revision += 1;
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible[1], Row::Session(fix));
        assert_eq!(visible[2], Row::Session(deploy));

        move_session_order(&mut state.sidebar, &state.model, &visible, fix, true).unwrap();
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible[1], Row::Session(deploy));
        assert_eq!(visible[2], Row::Session(fix));
        assert!(
            move_session_order(&mut state.sidebar, &state.model, &visible, deploy, false).is_err()
        );
    }

    #[test]
    fn chat_groups_can_be_manually_ordered_and_reset() {
        let mut state = booted(100, 30);
        let sessions: Vec<_> = state
            .model
            .sessions()
            .map(|session| session.id)
            .take(2)
            .collect();
        super::add_session_to_group(&mut state.sidebar, sessions[0], "zeta".to_string());
        super::add_session_to_group(&mut state.sidebar, sessions[1], "alpha".to_string());
        state.sidebar.shape_revision += 1;
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible[0], Row::Group(super::group_row_id("alpha")));
        assert_eq!(visible[2], Row::Group(super::group_row_id("zeta")));

        super::move_group_order(
            &mut state.sidebar,
            &visible,
            super::group_row_id("alpha"),
            true,
        )
        .unwrap();
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible[0], Row::Group(super::group_row_id("zeta")));
        assert_eq!(visible[2], Row::Group(super::group_row_id("alpha")));
        assert_eq!(
            state.sidebar.session_group_order,
            vec!["zeta".to_string(), "alpha".to_string()]
        );

        super::rename_group(&mut state.sidebar, "alpha", "beta".to_string()).unwrap();
        assert_eq!(
            state.sidebar.session_group_order,
            vec!["zeta".to_string(), "beta".to_string()]
        );
        let mut prefs = crate::prefs::Prefs::default();
        crate::sidebar::write_prefs(&state.sidebar, &mut prefs);
        assert_eq!(prefs.session_group_order, vec!["zeta", "beta"]);

        assert_eq!(
            update(
                &mut state,
                Action::Command(Command::new("sidebar.resetGroupOrder")),
            ),
            vec![Effect::SavePrefs]
        );
        assert!(state.sidebar.session_group_order.is_empty());
        let visible = rows(&state.sidebar, &state.model);
        assert_eq!(visible[0], Row::Group(super::group_row_id("beta")));
    }

    #[test]
    fn readding_a_chat_to_its_group_preserves_group_state() {
        let state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        let mut sidebar = crate::sidebar::State::default();
        super::add_session_to_group(&mut sidebar, session, "release".to_string());
        sidebar.collapsed_groups.insert("release".to_string());
        sidebar.session_group_order.push("release".to_string());

        super::add_session_to_group(&mut sidebar, session, "release".to_string());

        assert_eq!(sidebar.session_groups.get("release"), Some(&vec![session]));
        assert!(sidebar.collapsed_groups.contains("release"));
        assert_eq!(sidebar.session_group_order, vec!["release"]);
    }

    #[test]
    fn removing_a_chat_removes_empty_group_state() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());
        state.sidebar.collapsed_groups.insert("release".to_string());
        assert!(crate::sidebar::remove_session(&mut state.sidebar, session));
        assert!(state.sidebar.session_groups.is_empty());
        assert!(state.sidebar.collapsed_groups.is_empty());
        assert!(!crate::sidebar::remove_session(&mut state.sidebar, session));
    }

    #[test]
    fn session_replacement_remaps_manual_order_once() {
        let state = booted(100, 30);
        let sessions: Vec<_> = state.model.sessions().map(|session| session.id).collect();
        let mut sidebar = crate::sidebar::State {
            session_order: vec![sessions[0], sessions[2]],
            session_groups: std::collections::BTreeMap::from([(
                "release".to_string(),
                vec![sessions[0]],
            )]),
            ..crate::sidebar::State::default()
        };
        assert!(crate::sidebar::replace_session_order(
            &mut sidebar,
            sessions[0],
            sessions[1],
        ));
        assert_eq!(sidebar.session_order, vec![sessions[1], sessions[2]]);
        assert_eq!(
            sidebar.session_groups.get("release"),
            Some(&vec![sessions[1]])
        );
        assert!(!crate::sidebar::replace_session_order(
            &mut sidebar,
            sessions[0],
            sessions[1],
        ));
    }

    #[test]
    fn manual_session_order_is_deduped_when_preferences_load() {
        let mut state = booted(100, 30);
        let sessions: Vec<_> = state.model.sessions().map(|session| session.id).collect();
        let prefs = crate::prefs::Prefs {
            session_order: vec![sessions[0], sessions[1], sessions[0]],
            ..crate::prefs::Prefs::default()
        };
        crate::sidebar::apply_prefs(&mut state.sidebar, &prefs);
        assert_eq!(state.prefs().session_order, vec![sessions[0], sessions[1]]);
    }

    #[test]
    fn rejected_project_moves_do_not_freeze_activity_ordering() {
        let mut state = booted(100, 30);
        let first = rows(&state.sidebar, &state.model)
            .iter()
            .find_map(|row| match row {
                Row::Project(project) => Some(*project),
                _ => None,
            })
            .unwrap();
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveProjectUp",
                first.to_string(),
            )),
        );
        assert!(state.prefs().project_order.is_empty());
    }

    #[test]
    fn alt_arrows_move_the_selected_project() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        update(&mut state, Action::Focus(Focus::Sidebar));
        let project_names = |state: &crate::app::AppState| {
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
        let initial = project_names(&state);
        state.sidebar.cursor = rows(&state.sidebar, &state.model)
            .iter()
            .copied()
            .find(|row| matches!(row, Row::Project(_)));
        press(&mut state, "alt+down");
        let moved = project_names(&state);
        assert_eq!(moved[0], initial[1]);
        assert_eq!(moved[1], initial[0]);
        let first = rows(&state.sidebar, &state.model)
            .iter()
            .find_map(|row| match row {
                Row::Project(project)
                    if state.model.project(*project).unwrap().name == initial[0] =>
                {
                    Some(*project)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(state.sidebar.cursor, Some(Row::Project(first)));
        press(&mut state, "alt+up");
        assert_eq!(project_names(&state), initial);
    }

    #[test]
    fn pinned_projects_cannot_move_across_the_pinned_boundary() {
        let mut state = booted(100, 30);
        let project_rows = |state: &crate::app::AppState| {
            rows(&state.sidebar, &state.model)
                .iter()
                .filter_map(|row| match row {
                    Row::Project(project) => Some(*project),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let initial = project_rows(&state);
        let bottom_pinned = initial[0];
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.pinProject",
                bottom_pinned.to_string(),
            )),
        );
        update(
            &mut state,
            Action::Command(Command::with_arg(
                "sidebar.moveProjectDown",
                bottom_pinned.to_string(),
            )),
        );
        assert_eq!(project_rows(&state)[0], bottom_pinned);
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
    fn collapsed_groups_show_the_most_urgent_member_status() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        let sessions: Vec<_> = state
            .model
            .sessions()
            .map(|session| session.id)
            .take(3)
            .collect();
        for session in &sessions {
            super::add_session_to_group(&mut state.sidebar, *session, "release".to_string());
            state
                .model
                .status
                .insert(*session, hl_core::SessionStatus::Idle);
            state.model.unread.remove(session);
        }
        state.sidebar.collapsed_groups.insert("release".to_string());
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
            None
        );

        state.model.unread.insert(sessions[0]);
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
            Some(('●', Role::StatusUnread))
        );
        state
            .model
            .status
            .insert(sessions[1], hl_core::SessionStatus::Failed);
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
            Some(('!', Role::StatusFailed))
        );
        state
            .model
            .status
            .insert(sessions[2], hl_core::SessionStatus::WaitingPermission);
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
            Some(('?', Role::StatusWaiting))
        );

        snooze(&mut state.sidebar, &state.model, sessions[2], None);
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
            Some(('!', Role::StatusFailed))
        );
        super::wake(&mut state.sidebar, sessions[2]);
        state.sidebar.filter = "release".into();
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
            None
        );
        state.sidebar.filter.clear();
        state.sidebar.collapsed_groups.remove("release");
        assert_eq!(
            collapsed_group_mark(&state.sidebar, &state.model, "release"),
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
    fn hidden_group_members_are_not_counted_or_rendered_as_empty_groups() {
        let mut state = booted(100, 30);
        let sessions: Vec<_> = state
            .model
            .sessions()
            .map(|session| session.id)
            .take(4)
            .collect();
        for session in &sessions {
            super::add_session_to_group(&mut state.sidebar, *session, "release".to_string());
        }
        snooze(&mut state.sidebar, &state.model, sessions[2], None);
        state
            .model
            .sessions
            .iter_mut()
            .find(|session| session.id == sessions[3])
            .unwrap()
            .archived = true;

        assert_eq!(
            super::visible_group_member_metas(&state.sidebar, &state.model, "release").len(),
            2
        );
        for session in &sessions[..2] {
            snooze(&mut state.sidebar, &state.model, *session, None);
        }
        state.sidebar.shape_revision += 1;
        assert!(
            !rows(&state.sidebar, &state.model)
                .iter()
                .any(|row| matches!(row, Row::Group(_)))
        );
    }

    #[test]
    fn pinning_a_chat_in_a_collapsed_group_selects_the_group() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        super::add_session_to_group(&mut state.sidebar, session, "release".to_string());
        state.sidebar.collapsed_groups.insert("release".to_string());

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.pin", session.to_string())),
        );

        assert_eq!(
            state.sidebar.cursor,
            Some(Row::Group(super::group_row_id("release")))
        );
    }

    #[test]
    fn show_more_skips_a_grouped_chat_when_selecting_the_revealed_chat() {
        let mut state = booted(100, 30);
        let project = state
            .model
            .projects()
            .find(|project| project.name == "website")
            .unwrap()
            .id;
        let project_sessions: Vec<_> = state.model.sessions_of(project);
        let grouped = project_sessions[INITIAL_SESSIONS].id;
        let expected = project_sessions[INITIAL_SESSIONS + 1].id;
        super::add_session_to_group(&mut state.sidebar, grouped, "release".to_string());
        state.sidebar.shape_revision += 1;
        state.sidebar.cursor = Some(Row::More(project));

        update(
            &mut state,
            Action::Command(Command::with_arg("sidebar.more", project.to_string())),
        );

        assert_eq!(state.sidebar.cursor, Some(Row::Session(expected)));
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

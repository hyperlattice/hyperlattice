use crate::prefs::Prefs;
use crate::transcript::Transcript;
use chrono::{DateTime, Utc};
use hl_core::{
    Account, AccountId, AgentEvent, Capabilities, EngineEvent, McpServerStatus, Project, ProjectId,
    PromptCommand, SessionConfig, SessionGoal, SessionId, SessionMeta, SessionStatus, TokenSpend,
    TokenUsage, UsageState,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

const MAX_TAG_LEN: usize = 24;

pub fn normalize_tag(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#').trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut normalized = String::new();
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_whitespace() {
            if !normalized.is_empty() && !prev_dash {
                normalized.push('-');
                prev_dash = true;
            }
            continue;
        }
        for lower in ch.to_lowercase() {
            if lower.is_alphanumeric() || matches!(lower, '-' | '_' | '/' | '.') {
                normalized.push(lower);
                prev_dash = lower == '-';
            }
        }
    }
    while normalized.ends_with('-') {
        normalized.pop();
    }
    if normalized.is_empty() || normalized.chars().count() > MAX_TAG_LEN {
        return None;
    }
    Some(normalized)
}

pub fn format_tags(tags: &[String]) -> String {
    tags.iter()
        .map(|tag| format!("#{tag}"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusMark {
    Idle,
    Running,
    Waiting,
    Failed,
    Unread,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Attention {
    Waiting,
    Failed,
    Unread,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub accounts: Vec<Account>,
    pub(crate) projects: Vec<Project>,
    pub(crate) sessions: Vec<SessionMeta>,
    pub status: HashMap<SessionId, SessionStatus>,
    pub unread: HashSet<SessionId>,
    pub attention_pending: HashSet<SessionId>,
    pub acknowledged_failures: HashSet<SessionId>,
    pub usage: HashMap<AccountId, UsageState>,
    pub usage_read_at: HashMap<AccountId, DateTime<Utc>>,
    pub capabilities: HashMap<AccountId, Capabilities>,
    pub configs: HashMap<SessionId, SessionConfig>,
    pub goals: HashMap<SessionId, SessionGoal>,
    pub tags: HashMap<SessionId, Vec<String>>,
    pub transcripts: HashMap<SessionId, Transcript>,
    pub prompt_commands: HashMap<SessionId, Vec<PromptCommand>>,
    pub token_usage: HashMap<SessionId, TokenUsage>,
    pub spend: HashMap<AccountId, TokenSpend>,
    pub mcp: HashMap<AccountId, Vec<McpServerStatus>>,
    pub active: Option<SessionId>,
    pub workspace: Option<ProjectId>,
    pub now: DateTime<Utc>,
    session_order_revision: u64,
    account_revision: u64,
    session_order_cache: SessionOrderCache,
    lookup_cache: LookupCache,
}

#[derive(Clone, Default)]
struct SessionOrderCache(RefCell<Option<Rc<SessionOrder>>>);

impl std::fmt::Debug for SessionOrderCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionOrderCache").finish_non_exhaustive()
    }
}

impl PartialEq for SessionOrderCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Default)]
struct LookupCache(RefCell<Option<Rc<Lookup>>>);

impl std::fmt::Debug for LookupCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LookupCache").finish_non_exhaustive()
    }
}

impl PartialEq for LookupCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug)]
struct Lookup {
    revision: u64,
    sessions: HashMap<SessionId, usize>,
    projects: HashMap<ProjectId, usize>,
}

#[derive(Clone, Debug)]
struct SessionOrder {
    revision: u64,
    projects: Vec<usize>,
    groups: Vec<(usize, Vec<usize>)>,
}

impl Model {
    pub fn new(now: DateTime<Utc>) -> Self {
        Self {
            accounts: Vec::new(),
            projects: Vec::new(),
            sessions: Vec::new(),
            status: HashMap::new(),
            unread: HashSet::new(),
            attention_pending: HashSet::new(),
            acknowledged_failures: HashSet::new(),
            usage: HashMap::new(),
            usage_read_at: HashMap::new(),
            capabilities: HashMap::new(),
            configs: HashMap::new(),
            goals: HashMap::new(),
            tags: HashMap::new(),
            transcripts: HashMap::new(),
            prompt_commands: HashMap::new(),
            token_usage: HashMap::new(),
            spend: HashMap::new(),
            mcp: HashMap::new(),
            active: None,
            workspace: None,
            now,
            session_order_revision: 0,
            account_revision: 0,
            session_order_cache: SessionOrderCache::default(),
            lookup_cache: LookupCache::default(),
        }
    }

    fn lookup(&self) -> Rc<Lookup> {
        if let Some(lookup) = self.lookup_cache.0.borrow().as_ref()
            && lookup.revision == self.session_order_revision
        {
            return Rc::clone(lookup);
        }
        let lookup = Rc::new(Lookup {
            revision: self.session_order_revision,
            sessions: self
                .sessions()
                .enumerate()
                .map(|(index, session)| (session.id, index))
                .collect(),
            projects: self
                .projects()
                .enumerate()
                .map(|(index, project)| (project.id, index))
                .collect(),
        });
        *self.lookup_cache.0.borrow_mut() = Some(Rc::clone(&lookup));
        lookup
    }

    pub(crate) fn sidebar_revisions(&self) -> (u64, u64) {
        (self.session_order_revision, self.account_revision)
    }

    pub(crate) fn session_order_revision(&self) -> u64 {
        self.session_order_revision
    }

    pub fn apply(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Snapshot(snapshot) => {
                self.accounts = snapshot.accounts;
                self.projects = snapshot.projects;
                self.sessions = snapshot.sessions;
                self.usage = snapshot.usage.into_iter().collect();
                self.usage_read_at = self
                    .usage
                    .iter()
                    .filter_map(|(&account, state)| {
                        matches!(state, UsageState::Fresh(_)).then_some((account, self.now))
                    })
                    .collect();
                self.capabilities = snapshot.capabilities.into_iter().collect();
                self.workspace = snapshot.workspace;
                self.session_order_revision += 1;
                self.account_revision += 1;
                self.forget_missing_sessions();
            }
            EngineEvent::AccountUpserted(account) => {
                upsert(&mut self.accounts, account, |a| a.id);
                self.account_revision += 1;
            }
            EngineEvent::AccountRemoved(account) => {
                self.accounts.retain(|known| known.id != account);
                self.usage.remove(&account);
                self.usage_read_at.remove(&account);
                self.spend.remove(&account);
                self.capabilities.remove(&account);
                self.mcp.remove(&account);
                self.account_revision += 1;
            }
            EngineEvent::ProjectUpserted(project) => {
                upsert(&mut self.projects, project, |p| p.id);
                self.session_order_revision += 1;
            }
            EngineEvent::ProjectRemoved(project) => {
                self.projects.retain(|known| known.id != project);
                self.session_order_revision += 1;
            }
            EngineEvent::PromptCommands { session, commands } => {
                self.prompt_commands.insert(session, commands);
            }
            EngineEvent::SessionUpserted(session) => {
                upsert(&mut self.sessions, session, |s| s.id);
                self.session_order_revision += 1;
            }
            EngineEvent::SessionRemoved(session) => {
                self.sessions.retain(|known| known.id != session);
                self.tags.remove(&session);
                self.session_order_revision += 1;
                self.forget_missing_sessions();
            }
            EngineEvent::SessionStatus { session, status } => {
                let was = self.status_of(session);
                if status != was {
                    self.acknowledged_failures.remove(&session);
                }
                self.status.insert(session, status);
            }
            EngineEvent::SessionConfig { session, config } => {
                self.configs.insert(session, config);
            }
            EngineEvent::SessionGoal { session, goal } => match goal {
                Some(goal) => {
                    self.goals.insert(session, goal);
                }
                None => {
                    self.goals.remove(&session);
                }
            },
            EngineEvent::Capabilities {
                account,
                capabilities,
            } => {
                self.capabilities.insert(account, capabilities);
                self.account_revision += 1;
            }
            EngineEvent::SessionReplaced { old, new } => {
                let id = new.id;
                self.sessions.retain(|known| known.id != old);
                upsert(&mut self.sessions, new, |s| s.id);
                if let Some(tags) = self.tags.remove(&old) {
                    self.tags.entry(id).or_insert(tags);
                }
                self.session_order_revision += 1;
                if self.active == Some(old) {
                    self.active = Some(id);
                }
                self.forget_missing_sessions();
            }
            EngineEvent::SessionReverted { session, turn } => {
                if let Some(transcript) = self.transcripts.get_mut(&session) {
                    transcript.truncate_to_turn(turn);
                }
                self.refresh_attention(session);
            }
            EngineEvent::SessionCleared { session } => {
                self.transcripts.insert(session, Transcript::default());
                self.token_usage.remove(&session);
                self.goals.remove(&session);
                self.attention_pending.remove(&session);
                self.unread.remove(&session);
                self.status.insert(session, SessionStatus::Idle);
            }
            EngineEvent::History { session, events } => {
                let mut transcript = Transcript::default();
                for event in events {
                    transcript.apply_owned(event);
                }
                self.transcripts.insert(session, transcript);
                self.refresh_attention(session);
            }
            EngineEvent::Launch(_) | EngineEvent::LoginLink { .. } => {}
            EngineEvent::Agent { session, event } => {
                let needs_input = matches!(
                    &event,
                    AgentEvent::PermissionRequest { .. }
                        | AgentEvent::QuestionRequest { .. }
                        | AgentEvent::PlanProposal(_)
                );
                let refresh = matches!(
                    &event,
                    AgentEvent::PermissionResolved { .. }
                        | AgentEvent::TurnEnded(_)
                        | AgentEvent::Error(_)
                        | AgentEvent::UserMessage(_)
                );
                let error = matches!(&event, AgentEvent::Error(_));
                self.transcripts
                    .entry(session)
                    .or_default()
                    .apply_owned(event);
                if error {
                    self.acknowledged_failures.remove(&session);
                }
                if needs_input {
                    self.attention_pending.insert(session);
                } else if refresh {
                    self.refresh_attention(session);
                }
                if self.active != Some(session) {
                    self.unread.insert(session);
                }
            }
            EngineEvent::TokenUsage { session, usage } => {
                self.token_usage.insert(session, usage);
            }
            EngineEvent::McpStatus { account, servers } => {
                self.mcp.insert(account, servers);
            }
            EngineEvent::Usage { account, state } => {
                if matches!(state, UsageState::Fresh(_)) {
                    self.usage_read_at.insert(account, self.now);
                } else {
                    self.usage_read_at.remove(&account);
                }
                self.usage.insert(account, state);
                self.account_revision += 1;
            }
            EngineEvent::TokenSpend { account, spend } => {
                self.spend.insert(account, spend);
            }
            EngineEvent::Notice(_) => {}
        }
    }

    fn forget_missing_sessions(&mut self) {
        let known: HashSet<SessionId> = self.sessions.iter().map(|session| session.id).collect();
        self.status.retain(|session, _| known.contains(session));
        self.unread.retain(|session| known.contains(session));
        self.attention_pending
            .retain(|session| known.contains(session));
        self.acknowledged_failures
            .retain(|session| known.contains(session));
        self.configs.retain(|session, _| known.contains(session));
        self.goals.retain(|session, _| known.contains(session));
        self.transcripts
            .retain(|session, _| known.contains(session));
        self.token_usage
            .retain(|session, _| known.contains(session));
        if self.active.is_some_and(|active| !known.contains(&active)) {
            self.active = None;
        }
    }

    pub fn account(&self, id: AccountId) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id == id)
    }

    pub fn signed_in(&self, account: &Account) -> bool {
        account.identity.is_some()
            || matches!(
                self.usage.get(&account.id),
                Some(UsageState::Fresh(_) | UsageState::Stale { .. })
            )
    }

    pub fn signed_in_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|account| self.signed_in(account))
    }

    pub fn signed_out_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|account| matches!(self.usage.get(&account.id), Some(UsageState::SignedOut)))
    }

    pub fn usage_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|account| self.usage.contains_key(&account.id) && self.signed_in(account))
    }

    pub fn session_accounts(&self) -> impl Iterator<Item = &Account> {
        self.accounts.iter().filter(|account| {
            self.capabilities.contains_key(&account.id)
                && !matches!(self.usage.get(&account.id), Some(UsageState::SignedOut))
        })
    }

    pub fn projects(&self) -> impl Iterator<Item = &Project> {
        self.projects.iter()
    }

    pub fn sessions(&self) -> impl Iterator<Item = &SessionMeta> {
        self.sessions.iter()
    }

    #[cfg(test)]
    pub(crate) fn sessions_mut(&mut self) -> impl Iterator<Item = &mut SessionMeta> {
        self.session_order_revision += 1;
        self.sessions.iter_mut()
    }

    pub(crate) fn set_session_branch(&mut self, id: SessionId, branch: Option<String>) {
        if let Some(session) = self.sessions.iter_mut().find(|session| session.id == id) {
            session.branch = branch;
        }
    }

    pub fn project(&self, id: ProjectId) -> Option<&Project> {
        self.lookup()
            .projects
            .get(&id)
            .and_then(|&index| self.projects.get(index))
    }

    pub fn session(&self, id: SessionId) -> Option<&SessionMeta> {
        self.lookup()
            .sessions
            .get(&id)
            .and_then(|&index| self.sessions.get(index))
    }

    pub fn active_session(&self) -> Option<&SessionMeta> {
        self.active.and_then(|id| self.session(id))
    }

    pub fn active_transcript(&self) -> Option<&Transcript> {
        self.active.and_then(|id| self.transcripts.get(&id))
    }

    pub fn session_tags(&self, session: SessionId) -> &[String] {
        self.tags
            .get(&session)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn has_tag(&self, session: SessionId, tag: &str) -> bool {
        self.tags
            .get(&session)
            .is_some_and(|tags| tags.iter().any(|existing| existing == tag))
    }

    pub fn all_tags(&self) -> Vec<(String, usize)> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for session in self.sessions().filter(|meta| !meta.archived) {
            if let Some(tags) = self.tags.get(&session.id) {
                for tag in tags {
                    *counts.entry(tag.clone()).or_insert(0) += 1;
                }
            }
        }
        counts.into_iter().collect()
    }

    pub fn add_tag(&mut self, session: SessionId, tag: String) -> bool {
        let Some(tag) = normalize_tag(&tag) else {
            return false;
        };
        let entry = self.tags.entry(session).or_default();
        if entry.iter().any(|existing| existing == &tag) {
            return false;
        }
        entry.push(tag);
        entry.sort();
        self.session_order_revision += 1;
        true
    }

    pub fn remove_tag(&mut self, session: SessionId, tag: &str) -> bool {
        let Some(tag) = normalize_tag(tag) else {
            return false;
        };
        let Some(entry) = self.tags.get_mut(&session) else {
            return false;
        };
        let before = entry.len();
        entry.retain(|existing| existing != &tag);
        if entry.len() == before {
            return false;
        }
        if entry.is_empty() {
            self.tags.remove(&session);
        }
        self.session_order_revision += 1;
        true
    }

    pub fn apply_tag_prefs(&mut self, prefs: &Prefs) {
        self.tags.clear();
        for (&session, raw_tags) in &prefs.session_tags {
            let mut normalized: Vec<String> = raw_tags
                .iter()
                .filter_map(|tag| normalize_tag(tag))
                .collect();
            normalized.sort();
            normalized.dedup();
            if !normalized.is_empty() {
                self.tags.insert(session, normalized);
            }
        }
        self.session_order_revision += 1;
    }

    pub fn write_tag_prefs(&self, prefs: &mut Prefs) {
        prefs.session_tags = self
            .tags
            .iter()
            .filter(|(_, tags)| !tags.is_empty())
            .map(|(&session, tags)| (session, tags.clone()))
            .collect();
    }

    pub fn status_of(&self, session: SessionId) -> SessionStatus {
        self.status.get(&session).copied().unwrap_or_default()
    }

    pub fn turn_running(&self, session: SessionId) -> bool {
        matches!(
            self.status_of(session),
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
    }

    pub fn mark(&self, session: SessionId) -> StatusMark {
        match self.status_of(session) {
            SessionStatus::WaitingPermission => StatusMark::Waiting,
            SessionStatus::Failed => StatusMark::Failed,
            SessionStatus::Running => StatusMark::Running,
            SessionStatus::Idle if self.unread.contains(&session) => StatusMark::Unread,
            SessionStatus::Idle => StatusMark::Idle,
        }
    }

    pub fn attention(&self, session: SessionId) -> Option<Attention> {
        if self.status_of(session) == SessionStatus::WaitingPermission
            || self.attention_pending.contains(&session)
        {
            return Some(Attention::Waiting);
        }
        if self.status_of(session) == SessionStatus::Failed
            && !self.acknowledged_failures.contains(&session)
        {
            return Some(Attention::Failed);
        }
        if self.status_of(session) == SessionStatus::Idle && self.unread.contains(&session) {
            return Some(Attention::Unread);
        }
        None
    }

    pub fn attention_count(&self) -> usize {
        self.sessions()
            .filter(|session| !session.archived)
            .filter(|session| Some(session.id) != self.active)
            .filter(|session| self.attention(session.id).is_some())
            .count()
    }

    pub fn acknowledge_failure(&mut self, session: SessionId) {
        if self.status_of(session) == SessionStatus::Failed {
            self.acknowledged_failures.insert(session);
        }
    }

    pub fn refresh_attention(&mut self, session: SessionId) {
        let pending = self.transcripts.get(&session).is_some_and(|transcript| {
            transcript.pending_permission().is_some()
                || transcript.pending_question().is_some()
                || transcript.pending_plan().is_some()
        });
        if pending {
            self.attention_pending.insert(session);
        } else {
            self.attention_pending.remove(&session);
        }
    }

    pub fn sessions_of(&self, project: ProjectId) -> Vec<&SessionMeta> {
        let order = self.session_order();
        order
            .groups
            .iter()
            .find(|(candidate, _)| self.projects[*candidate].id == project)
            .map(|(_, sessions)| {
                sessions
                    .iter()
                    .map(|&index| &self.sessions[index])
                    .collect()
            })
            .unwrap_or_default()
    }

    fn session_order(&self) -> Rc<SessionOrder> {
        if let Some(order) = self
            .session_order_cache
            .0
            .borrow()
            .as_ref()
            .filter(|order| order.revision == self.session_order_revision)
            .cloned()
        {
            return order;
        }

        let mut newest = HashMap::new();
        let mut grouped: HashMap<ProjectId, Vec<usize>> = HashMap::new();
        for (index, session) in self.sessions.iter().enumerate() {
            if session.archived {
                continue;
            }
            newest
                .entry(session.project)
                .and_modify(|at: &mut DateTime<Utc>| *at = (*at).max(session.updated_at))
                .or_insert(session.updated_at);
            grouped.entry(session.project).or_default().push(index);
        }
        for sessions in grouped.values_mut() {
            sessions.sort_by(|&a, &b| {
                let a = &self.sessions[a];
                let b = &self.sessions[b];
                b.updated_at.cmp(&a.updated_at).then(a.title.cmp(&b.title))
            });
        }
        let mut projects: Vec<usize> = (0..self.projects.len()).collect();
        projects.sort_by(|&a, &b| {
            let a_project = &self.projects[a];
            let b_project = &self.projects[b];
            newest
                .get(&b_project.id)
                .cmp(&newest.get(&a_project.id))
                .then(a_project.name.cmp(&b_project.name))
        });
        let groups = projects
            .iter()
            .map(|&project| {
                let sessions = grouped
                    .remove(&self.projects[project].id)
                    .unwrap_or_default();
                (project, sessions)
            })
            .collect();
        let order = Rc::new(SessionOrder {
            revision: self.session_order_revision,
            projects,
            groups,
        });
        *self.session_order_cache.0.borrow_mut() = Some(Rc::clone(&order));
        order
    }

    pub fn projects_newest_first(&self) -> Vec<&Project> {
        self.session_order()
            .projects
            .iter()
            .map(|&index| &self.projects[index])
            .collect()
    }

    pub fn sessions_by_project_newest_first(&self) -> Vec<(&Project, Vec<&SessionMeta>)> {
        self.session_order()
            .groups
            .iter()
            .map(|&(project, ref sessions)| {
                (
                    &self.projects[project],
                    sessions
                        .iter()
                        .map(|&index| &self.sessions[index])
                        .collect(),
                )
            })
            .collect()
    }

    pub fn sessions_in_sidebar_order(&self) -> Vec<SessionId> {
        self.sessions_by_project_newest_first()
            .into_iter()
            .flat_map(|(_, sessions)| sessions)
            .map(|session| session.id)
            .collect()
    }

    pub fn usage_summary(&self, account: AccountId) -> String {
        match self.usage.get(&account) {
            None => "no reading yet".into(),
            Some(UsageState::Unavailable(reason)) => reason.clone(),
            Some(UsageState::SignedOut) => "Signed out".into(),
            Some(state) => state
                .windows()
                .iter()
                .map(|window| format!("{} {:.0}%", window.label, window.used_pct))
                .collect::<Vec<_>>()
                .join("  "),
        }
    }
}

fn upsert<T, K: PartialEq>(items: &mut Vec<T>, item: T, key: impl Fn(&T) -> K) {
    match items.iter_mut().find(|known| key(known) == key(&item)) {
        Some(known) => *known = item,
        None => items.push(item),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::Snapshot;
    use std::path::PathBuf;

    fn project(index: u128, name: &str) -> Project {
        Project {
            id: ProjectId::from_u128(index),
            root: PathBuf::from(format!("/{name}")),
            name: name.into(),
        }
    }

    fn session(index: u128, project: ProjectId, minutes: i64, archived: bool) -> SessionMeta {
        SessionMeta {
            id: SessionId::from_u128(index),
            account: AccountId::from_u128(1),
            project,
            title: format!("session-{index}"),
            cwd: PathBuf::from("/tmp"),
            branch: None,
            updated_at: Utc::now() - chrono::Duration::minutes(minutes),
            archived,
            worktree: false,
            parent: None,
        }
    }

    #[test]
    fn session_order_refreshes_after_session_upserts() {
        let first = project(1, "first");
        let second = project(2, "second");
        let older = session(3, first.id, 20, false);
        let newer = session(4, second.id, 10, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![first.clone(), second.clone()],
            sessions: vec![older.clone(), newer],
            usage: Vec::new(),
            capabilities: Vec::new(),
            workspace: None,
        }));

        assert_eq!(
            model.projects_newest_first()[0].id,
            second.id,
            "newest session orders its project first"
        );
        assert_eq!(
            model.sessions_by_project_newest_first()[0].1[0].id,
            SessionId::from_u128(4)
        );

        let mut updated = older;
        updated.updated_at = Utc::now();
        model.apply(EngineEvent::SessionUpserted(updated));

        assert_eq!(
            model.projects_newest_first()[0].id,
            first.id,
            "an upsert invalidates the cached project order"
        );
        assert_eq!(
            model.sessions_by_project_newest_first()[0].1[0].id,
            SessionId::from_u128(3)
        );
    }

    #[test]
    fn session_and_project_lookups_refresh_after_upserts() {
        let project = project(1, "first");
        let session = session(2, project.id, 10, false);
        let session_id = session.id;
        let project_id = project.id;
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![project],
            sessions: vec![session],
            usage: Vec::new(),
            capabilities: Vec::new(),
            workspace: None,
        }));
        assert_eq!(model.session(session_id).unwrap().title, "session-2");
        assert_eq!(model.project(project_id).unwrap().name, "first");

        let mut renamed_session = model.session(session_id).unwrap().clone();
        renamed_session.title = "renamed-session".into();
        model.apply(EngineEvent::SessionUpserted(renamed_session));
        assert_eq!(model.session(session_id).unwrap().title, "renamed-session");

        let mut renamed_project = model.project(project_id).unwrap().clone();
        renamed_project.name = "renamed-project".into();
        model.apply(EngineEvent::ProjectUpserted(renamed_project));
        assert_eq!(model.project(project_id).unwrap().name, "renamed-project");

        model.apply(EngineEvent::SessionRemoved(session_id));
        assert!(model.session(session_id).is_none());
    }

    #[test]
    fn session_tags_normalize_migrate_and_round_trip_through_prefs() {
        assert_eq!(normalize_tag(" #Bug Fix "), Some("bug-fix".into()));
        assert_eq!(normalize_tag("PR/123"), Some("pr/123".into()));
        assert_eq!(normalize_tag("   #  "), None);
        assert_eq!(normalize_tag(&"a".repeat(25)), None);

        let proj = project(1, "app");
        let first = session(10, proj.id, 5, false);
        let second = session(11, proj.id, 10, false);
        let replaced = session(12, proj.id, 1, false);
        let mut model = Model::new(Utc::now());
        model.apply(EngineEvent::Snapshot(Snapshot {
            accounts: Vec::new(),
            projects: vec![proj],
            sessions: vec![first.clone(), second.clone()],
            usage: Vec::new(),
            capabilities: Vec::new(),
            workspace: None,
        }));

        assert!(model.add_tag(first.id, "#Urgent".into()));
        assert!(!model.add_tag(first.id, "urgent".into()));
        assert!(model.add_tag(first.id, "bug".into()));
        assert!(model.add_tag(second.id, "bug".into()));
        assert_eq!(model.session_tags(first.id), &["bug", "urgent"]);
        assert_eq!(
            model.all_tags(),
            vec![("bug".into(), 2), ("urgent".into(), 1)]
        );

        let mut prefs = Prefs::default();
        model.write_tag_prefs(&mut prefs);
        let mut reloaded = Model::new(Utc::now());
        reloaded.apply_tag_prefs(&prefs);
        assert_eq!(reloaded.session_tags(first.id), &["bug", "urgent"]);

        model.apply(EngineEvent::SessionReplaced {
            old: first.id,
            new: replaced.clone(),
        });
        assert!(model.session_tags(first.id).is_empty());
        assert_eq!(model.session_tags(replaced.id), &["bug", "urgent"]);

        assert!(model.remove_tag(replaced.id, "bug"));
        assert_eq!(model.session_tags(replaced.id), &["urgent"]);
        model.apply(EngineEvent::SessionRemoved(replaced.id));
        assert!(model.session_tags(replaced.id).is_empty());
    }
}

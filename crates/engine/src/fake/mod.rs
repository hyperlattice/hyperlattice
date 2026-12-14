mod fixture;
mod script;

pub use fixture::{Fixture, default_config, fixture};
pub use script::{
    after_permission, after_plan, after_question, review_events, suggested_next_prompt, turn_events,
};

use crate::EngineHandle;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hl_core::{
    AccountId, AgentEvent, Capabilities, EngineCommand, EngineEvent, HistorySearchHit,
    McpServerStatus, McpState, Notice, NoticeLevel, PlanDecision, Project, ProjectId,
    QuestionAnswers, ReviewTarget, SessionConfig, SessionGoal, SessionId, SessionMeta,
    SessionSetting, SessionStatus, StopReason, SubagentInfo, TokenUsage, ToolStatus,
    TurnQueueChange, TurnQueueEntry, TurnQueueId, TurnQueueKind, UsageState, event_matches_search,
};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Clone, Debug)]
pub struct FakeOptions {
    pub now: DateTime<Utc>,
    pub step_delay: Duration,
    pub fixture_root: Option<PathBuf>,
}

impl Default for FakeOptions {
    fn default() -> Self {
        Self {
            now: Utc::now(),
            step_delay: Duration::from_millis(45),
            fixture_root: None,
        }
    }
}

pub fn spawn(options: FakeOptions) -> EngineHandle {
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::unbounded_channel();
    tokio::spawn(run(options, command_rx, event_tx));
    EngineHandle {
        commands: command_tx,
        events: event_rx,
    }
}

enum Control {
    Cancel,
    Permission(bool),
    Question(QuestionAnswers),
    Plan(PlanDecision),
    Steer(String),
}

enum FakeQueuedWork {
    Prompt {
        id: TurnQueueId,
        text: String,
        attachment_count: usize,
        attachment_revision: u32,
    },
    Compact {
        id: TurnQueueId,
        instructions: Option<String>,
    },
    Review {
        id: TurnQueueId,
        target: ReviewTarget,
    },
}

impl FakeQueuedWork {
    fn id(&self) -> TurnQueueId {
        match self {
            Self::Prompt { id, .. } | Self::Compact { id, .. } | Self::Review { id, .. } => *id,
        }
    }
}

struct World {
    now: DateTime<Utc>,
    step_delay: Duration,
    events: mpsc::UnboundedSender<EngineEvent>,
    accounts: Vec<hl_core::Account>,
    projects: Vec<Project>,
    sessions: Vec<SessionMeta>,
    configs: HashMap<SessionId, SessionConfig>,
    goals: HashMap<SessionId, SessionGoal>,
    histories: HashMap<SessionId, Vec<AgentEvent>>,
    tokens: HashMap<SessionId, TokenUsage>,
    mcp: HashMap<AccountId, Vec<McpServerStatus>>,
    capabilities: Vec<(AccountId, Capabilities)>,
    prompt_suggestion_accounts: Vec<AccountId>,
    usage: Vec<(AccountId, UsageState)>,
    turns: HashMap<SessionId, mpsc::UnboundedSender<Control>>,
    turn_queues: HashMap<SessionId, VecDeque<FakeQueuedWork>>,
    turn_finished: mpsc::UnboundedSender<SessionId>,
    counter: u32,
}

async fn run(
    options: FakeOptions,
    mut commands: mpsc::UnboundedReceiver<EngineCommand>,
    events: mpsc::UnboundedSender<EngineEvent>,
) {
    let mut fixture = fixture(options.now);
    if let Some(root) = options.fixture_root {
        for project in &mut fixture.snapshot.projects {
            project.root = root.clone();
        }
        for session in &mut fixture.snapshot.sessions {
            session.cwd = root.clone();
        }
    }
    let (waiting, streaming) = (fixture.waiting, fixture.streaming);
    let (turn_finished, mut turn_finished_rx) = mpsc::unbounded_channel();
    let mut world = World {
        now: options.now,
        step_delay: options.step_delay,
        events,
        accounts: fixture.snapshot.accounts.clone(),
        projects: fixture.snapshot.projects.clone(),
        sessions: fixture.snapshot.sessions.clone(),
        configs: HashMap::new(),
        goals: HashMap::new(),
        histories: HashMap::new(),
        tokens: HashMap::new(),
        mcp: HashMap::new(),
        capabilities: fixture.snapshot.capabilities.clone(),
        prompt_suggestion_accounts: fixture.prompt_suggestion_accounts.clone(),
        usage: fixture.snapshot.usage.clone(),
        turns: HashMap::new(),
        turn_queues: HashMap::new(),
        turn_finished,
        counter: 0,
    };
    for event in fixture.startup_events() {
        match &event {
            EngineEvent::SessionConfig { session, config } => {
                world.configs.insert(*session, config.clone());
            }
            EngineEvent::History {
                session, events, ..
            } => {
                world.histories.insert(*session, events.clone());
            }
            EngineEvent::TokenUsage { session, usage } => {
                world.tokens.insert(*session, usage.clone());
            }
            EngineEvent::McpStatus { account, servers } => {
                world.mcp.insert(*account, servers.clone());
            }
            _ => {}
        }
        world.emit(event);
    }
    world.start_turn(waiting, None);
    world.start_turn(streaming, Some("profile the request path"));

    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else {
                    break;
                };
                if command == EngineCommand::Shutdown {
                    break;
                }
                world.handle(command);
            }
            finished = turn_finished_rx.recv() => {
                let Some(session) = finished else {
                    break;
                };
                world.start_next_queued(session);
            }
        }
    }
}

fn push_event_text(out: &mut String, event: &AgentEvent) {
    match event {
        AgentEvent::UserMessage(text)
        | AgentEvent::TextDelta(text)
        | AgentEvent::ThoughtDelta(text)
        | AgentEvent::StatusNote(text) => {
            out.push_str(text);
            out.push('\n');
        }
        AgentEvent::ShellOutput {
            command, output, ..
        } => {
            out.push_str(command);
            out.push('\n');
            out.push_str(output);
            out.push('\n');
        }
        AgentEvent::ToolCall(call) => {
            out.push_str(&call.title);
            out.push('\n');
            for content in &call.content {
                match content {
                    hl_core::ToolContent::Text(text) => out.push_str(text),
                    hl_core::ToolContent::Terminal(terminal) => {
                        out.push_str(&terminal.command);
                        out.push('\n');
                        out.push_str(&terminal.output);
                    }
                    hl_core::ToolContent::Diff(diff) => {
                        if let Some(old) = &diff.old_text {
                            out.push_str(old);
                            out.push('\n');
                        }
                        out.push_str(&diff.new_text);
                    }
                }
                out.push('\n');
            }
        }
        AgentEvent::ToolUpdate(update) => {
            if let Some(title) = &update.title {
                out.push_str(title);
                out.push('\n');
            }
        }
        AgentEvent::Error(error) => {
            out.push_str(&error.message);
            out.push('\n');
        }
        _ => {}
    }
}

fn search_snippet(text: &str, query: &str) -> Option<String> {
    let lowered = text.to_lowercase();
    let at = lowered.find(query)?;
    let end = (at + query.len()).min(lowered.len());
    let mut start = at.saturating_sub(48);
    while !lowered.is_char_boundary(start) {
        start -= 1;
    }
    let mut stop = (end + 48).min(lowered.len());
    while stop < lowered.len() && !lowered.is_char_boundary(stop) {
        stop += 1;
    }
    Some(
        lowered[start..stop]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    )
}

fn history_cursor(events: &[AgentEvent], seq: usize) -> u64 {
    let mut hash = xxhash_rust::xxh3::xxh3_64(b"hyperlattice-history-event-chain-v1");
    for event in events.iter().take(seq) {
        let bytes = bincode::serialize(event).expect("fake history event serializes");
        hash = xxhash_rust::xxh3::xxh3_64_with_seed(&bytes, hash);
    }
    hash
}

fn search_fake_histories(
    sessions: &[SessionMeta],
    histories: &HashMap<SessionId, Vec<AgentEvent>>,
    query: &str,
    limit: usize,
) -> Vec<HistorySearchHit> {
    let folded = query.to_lowercase();
    let mut hits: Vec<_> = sessions
        .iter()
        .filter_map(|session| {
            let title_match = session.title.to_lowercase().contains(&folded);
            let mut text = String::new();
            for event in histories.get(&session.id).into_iter().flatten() {
                push_event_text(&mut text, event);
            }
            let snippet = search_snippet(&text, &folded);
            (title_match || snippet.is_some()).then(|| HistorySearchHit {
                session: session.id,
                title: session.title.clone(),
                updated_at: session.updated_at,
                title_match,
                snippet,
            })
        })
        .collect();
    hits.sort_by(|a, b| {
        b.title_match
            .cmp(&a.title_match)
            .then(b.updated_at.cmp(&a.updated_at))
            .then(a.session.cmp(&b.session))
    });
    hits.truncate(limit);
    hits
}

impl World {
    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn emit_history(&self, session: SessionId, events: Vec<AgentEvent>, complete: bool) {
        let next_seq = events.len();
        let cursor_hash = history_cursor(&events, next_seq);
        self.emit(EngineEvent::History {
            session,
            events,
            complete,
            base_seq: 0,
            next_seq: next_seq as u64,
            cursor_hash,
            reset: true,
            speculative_tail: false,
            has_more: false,
        });
    }

    fn tick(&mut self) -> DateTime<Utc> {
        self.counter += 1;
        self.now + ChronoDuration::seconds(i64::from(self.counter))
    }

    fn account_name(&self, account: AccountId) -> String {
        self.accounts
            .iter()
            .find(|candidate| candidate.id == account)
            .map_or_else(|| "account".into(), |candidate| candidate.display_name())
    }

    fn account_supports_prompt_suggestions(&self, session: SessionId) -> bool {
        let Some(account) = self
            .sessions
            .iter()
            .find(|candidate| candidate.id == session)
            .map(|meta| meta.account)
        else {
            return false;
        };
        self.prompt_suggestion_accounts.contains(&account)
    }

    fn emit_default_config(&mut self, session: &SessionMeta) {
        let config = self
            .capabilities
            .iter()
            .find(|(account, _)| *account == session.account)
            .map(|(_, capabilities)| default_config(capabilities))
            .unwrap_or_default();
        self.configs.insert(session.id, config.clone());
        self.emit(EngineEvent::SessionConfig {
            session: session.id,
            config,
        });
    }

    fn turn_is_live(&self, session: SessionId) -> bool {
        self.turns
            .get(&session)
            .is_some_and(|control| !control.is_closed())
    }

    fn queue_entry(work: &FakeQueuedWork) -> TurnQueueEntry {
        let (id, kind, text, attachment_count, attachment_revision) = match work {
            FakeQueuedWork::Prompt {
                id,
                text,
                attachment_count,
                attachment_revision,
            } => (
                *id,
                TurnQueueKind::Prompt,
                text.clone(),
                *attachment_count,
                *attachment_revision,
            ),
            FakeQueuedWork::Compact { id, instructions } => (
                *id,
                TurnQueueKind::Compact,
                instructions
                    .as_deref()
                    .filter(|text| !text.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| "Compact the conversation".into()),
                0,
                0,
            ),
            FakeQueuedWork::Review { id, target } => {
                let text = match target {
                    ReviewTarget::Uncommitted => "Review uncommitted changes".into(),
                    ReviewTarget::BaseBranch(branch) => format!("Review changes against {branch}"),
                    ReviewTarget::Commit(commit) => format!("Review commit {commit}"),
                    ReviewTarget::Custom(instructions) => instructions.clone(),
                };
                (*id, TurnQueueKind::Review, text, 0, 0)
            }
        };
        TurnQueueEntry {
            id,
            kind,
            text: text.into(),
            attachment_count,
            attachment_revision,
        }
    }

    fn emit_turn_queue(&self, session: SessionId) {
        let entries = self
            .turn_queues
            .get(&session)
            .map(|queue| queue.iter().map(Self::queue_entry).collect())
            .unwrap_or_default();
        self.emit(EngineEvent::TurnQueue { session, entries });
    }

    fn emit_turn_queue_change(&self, session: SessionId, change: TurnQueueChange) {
        self.emit(EngineEvent::TurnQueueChanges {
            session,
            changes: vec![change],
        });
    }

    fn enqueue_work(&mut self, session: SessionId, work: FakeQueuedWork) {
        let entry = {
            let queue = self.turn_queues.entry(session).or_default();
            if let Some(existing) = queue.iter().find(|queued| queued.id() == work.id()) {
                Self::queue_entry(existing)
            } else {
                queue.push_back(work);
                Self::queue_entry(queue.back().expect("a queued work item was just pushed"))
            }
        };
        self.emit_turn_queue_change(session, TurnQueueChange::Enqueued { entry });
    }

    fn enqueue_prompt(
        &mut self,
        session: SessionId,
        id: TurnQueueId,
        text: String,
        attachment_count: usize,
    ) {
        self.enqueue_work(
            session,
            FakeQueuedWork::Prompt {
                id,
                text,
                attachment_count,
                attachment_revision: 0,
            },
        );
    }

    fn compact_session(&mut self, session: SessionId, instructions: Option<String>) {
        let before = self.tokens.get(&session).map(TokenUsage::context_used);
        let after = before.map(|used| (used / 4).max(1_200)).unwrap_or(1_200);
        let summary = match instructions.filter(|text| !text.trim().is_empty()) {
            Some(focus) => format!("Compacted conversation focusing on: {focus}"),
            None => "Summarized earlier turns to free context window space.".into(),
        };
        let usage = TokenUsage {
            input_tokens: after,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            context_window: 200_000,
            cost_usd: self.tokens.get(&session).and_then(|u| u.cost_usd),
        };
        self.tokens.insert(session, usage.clone());
        self.emit(EngineEvent::TokenUsage { session, usage });
        self.start_events(
            session,
            vec![
                AgentEvent::Compacted {
                    summary,
                    before_tokens: before,
                    after_tokens: Some(after),
                },
                AgentEvent::TurnEnded(StopReason::EndTurn),
            ],
            false,
            None,
        );
    }

    fn start_review(&mut self, session: SessionId, target: ReviewTarget) {
        let events = review_events(&target);
        self.bump_tokens(session, 3_200, 850);
        let supports_suggestions = self.account_supports_prompt_suggestions(session);
        if supports_suggestions {
            self.emit(EngineEvent::PromptSuggestion {
                session,
                suggestion: None,
            });
        }
        let next_prompt = supports_suggestions
            .then(|| suggested_next_prompt("review"))
            .flatten();
        self.start_events(session, events, false, next_prompt);
    }

    fn submit_prompt(&mut self, session: SessionId, text: String) {
        let updated_at = self.tick();
        self.update_session(session, |meta| {
            meta.updated_at = updated_at;
            if meta.title == NEW_SESSION_TITLE {
                meta.title = title_from_prompt(&text);
            }
        });
        self.bump_tokens(session, 1_800, 620);
        self.start_turn(session, Some(&text));
    }

    fn start_next_queued(&mut self, session: SessionId) {
        let Some(work) = self
            .turn_queues
            .get_mut(&session)
            .and_then(VecDeque::pop_front)
        else {
            return;
        };
        if self
            .turn_queues
            .get(&session)
            .is_some_and(VecDeque::is_empty)
        {
            self.turn_queues.remove(&session);
        }
        self.emit_turn_queue_change(session, TurnQueueChange::Removed { id: work.id() });
        match work {
            FakeQueuedWork::Prompt { text, .. } => {
                let updated_at = self.tick();
                self.update_session(session, |meta| {
                    meta.updated_at = updated_at;
                    if meta.title == NEW_SESSION_TITLE {
                        meta.title = title_from_prompt(&text);
                    }
                });
                self.bump_tokens(session, 1_800, 620);
                self.start_turn(session, Some(&text));
            }
            FakeQueuedWork::Compact { instructions, .. } => {
                self.compact_session(session, instructions);
            }
            FakeQueuedWork::Review { target, .. } => {
                self.start_review(session, target);
            }
        }
    }

    fn start_events(
        &mut self,
        session: SessionId,
        lead: Vec<AgentEvent>,
        parked: bool,
        next_prompt: Option<String>,
    ) {
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        self.turns.insert(session, control_tx);
        self.counter += 1;
        let number = self.counter;
        tokio::spawn(play_turn(Turn {
            session,
            events: self.events.clone(),
            finished: self.turn_finished.clone(),
            control: control_rx,
            lead,
            parked,
            number,
            step_delay: self.step_delay,
            next_prompt,
        }));
    }

    fn start_turn(&mut self, session: SessionId, prompt: Option<&str>) {
        let supports_suggestions = self.account_supports_prompt_suggestions(session);
        let (lead, parked) = match prompt {
            Some(prompt) => {
                if supports_suggestions {
                    self.emit(EngineEvent::PromptSuggestion {
                        session,
                        suggestion: None,
                    });
                }
                self.counter += 1;
                let events = turn_events(prompt, self.counter);
                self.histories
                    .entry(session)
                    .or_default()
                    .push(AgentEvent::UserMessage(prompt.to_owned()));
                self.emit(EngineEvent::Agent {
                    session,
                    event: AgentEvent::UserMessage(prompt.to_owned()),
                });
                (events, false)
            }
            None => (Vec::new(), true),
        };
        let next_prompt = supports_suggestions
            .then(|| {
                prompt.map_or_else(
                    || Some("Add a regression test for the retry backoff".into()),
                    suggested_next_prompt,
                )
            })
            .flatten();
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        self.turns.insert(session, control_tx);
        let number = self.counter;
        tokio::spawn(play_turn(Turn {
            session,
            events: self.events.clone(),
            finished: self.turn_finished.clone(),
            control: control_rx,
            lead,
            parked,
            number,
            step_delay: self.step_delay,
            next_prompt,
        }));
    }

    fn bump_tokens(&mut self, session: SessionId, input: u64, output: u64) {
        let entry = self.tokens.entry(session).or_insert_with(|| TokenUsage {
            context_window: 200_000,
            ..TokenUsage::default()
        });
        entry.input_tokens = entry.input_tokens.saturating_add(input);
        entry.output_tokens = entry.output_tokens.saturating_add(output);
        entry.cost_usd = Some(entry.cost_usd.unwrap_or(0.0) + 0.02);
        let usage = entry.clone();
        self.emit(EngineEvent::TokenUsage { session, usage });
    }

    fn create_session(&mut self, account: AccountId, project: ProjectId, cwd: Option<PathBuf>) {
        let Some(root) = self
            .projects
            .iter()
            .find(|candidate| candidate.id == project)
            .map(|project| project.root.clone())
        else {
            return self.warn("The project no longer exists.");
        };
        let session = SessionMeta {
            id: SessionId::random(),
            account,
            project,
            title: NEW_SESSION_TITLE.into(),
            cwd: cwd.unwrap_or(root),
            branch: Some("main".into()),
            updated_at: self.tick(),
            archived: false,
            worktree: false,
            parent: None,
        };
        self.sessions.push(session.clone());
        self.emit(EngineEvent::SessionUpserted(session.clone()));
        self.emit_default_config(&session);
    }

    fn handle(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::AddProject { root } => {
                let name = root
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| root.to_string_lossy().into_owned());
                let project = Project {
                    id: crate::history::project_id(&root),
                    root,
                    name,
                };
                if let Some(existing) = self
                    .projects
                    .iter_mut()
                    .find(|candidate| candidate.id == project.id)
                {
                    *existing = project.clone();
                } else {
                    self.projects.push(project.clone());
                }
                self.emit(EngineEvent::ProjectUpserted(project));
            }
            EngineCommand::RemoveProject { project } => {
                let removed: Vec<SessionId> = self
                    .sessions
                    .iter()
                    .filter(|session| session.project == project)
                    .map(|session| session.id)
                    .collect();
                self.sessions.retain(|session| session.project != project);
                self.projects.retain(|candidate| candidate.id != project);
                for session in removed {
                    self.turns.remove(&session);
                    self.emit(EngineEvent::SessionRemoved(session));
                }
                self.emit(EngineEvent::ProjectRemoved(project));
            }
            EngineCommand::CreateSession { account, project } => {
                self.create_session(account, project, None);
            }
            EngineCommand::CreateSessionIn {
                account,
                project,
                cwd,
            } => {
                self.create_session(account, project, Some(cwd));
            }
            EngineCommand::CreateWorktreeSession {
                account,
                project,
                branch,
            } => {
                let Some(root) = self
                    .projects
                    .iter()
                    .find(|candidate| candidate.id == project)
                    .map(|project| project.root.clone())
                else {
                    return self.warn("The project no longer exists.");
                };
                let branch = branch
                    .filter(|b| !b.trim().is_empty())
                    .unwrap_or_else(|| format!("wt/{}", self.counter + 1));
                let session = SessionMeta {
                    id: SessionId::random(),
                    account,
                    project,
                    title: format!("worktree:{branch}"),
                    cwd: root.join(".worktrees").join(branch.replace('/', "-")),
                    branch: Some(branch),
                    updated_at: self.tick(),
                    archived: false,
                    worktree: true,
                    parent: None,
                };
                self.sessions.push(session.clone());
                self.emit(EngineEvent::SessionUpserted(session.clone()));
                self.emit_default_config(&session);
            }
            EngineCommand::ForkSession { session, at_turn } => {
                let Some(original) = self
                    .sessions
                    .iter()
                    .find(|meta| meta.id == session)
                    .cloned()
                else {
                    return self.warn("The session no longer exists.");
                };
                let forked = SessionMeta {
                    id: SessionId::random(),
                    title: format!("{} (fork)", original.title),
                    updated_at: self.tick(),
                    parent: Some(session),
                    ..original
                };
                let mut history = self.histories.get(&session).cloned().unwrap_or_default();
                if let Some(turn) = at_turn {
                    history = truncate_history(&history, turn);
                }
                history.push(AgentEvent::StatusNote(format!(
                    "Forked from {}",
                    original.title
                )));
                self.sessions.push(forked.clone());
                self.histories.insert(forked.id, history.clone());
                let config = self.configs.get(&session).cloned().unwrap_or_else(|| {
                    self.capabilities
                        .iter()
                        .find(|(account, _)| *account == forked.account)
                        .map(|(_, capabilities)| default_config(capabilities))
                        .unwrap_or_default()
                });
                self.configs.insert(forked.id, config.clone());
                self.emit(EngineEvent::SessionUpserted(forked.clone()));
                self.emit(EngineEvent::SessionConfig {
                    session: forked.id,
                    config,
                });
                self.emit_history(forked.id, history, true);
                if let Some(usage) = self.tokens.get(&session).cloned() {
                    self.tokens.insert(forked.id, usage.clone());
                    self.emit(EngineEvent::TokenUsage {
                        session: forked.id,
                        usage,
                    });
                }
            }
            EngineCommand::CloneSession { session } => {
                let Some(original) = self
                    .sessions
                    .iter()
                    .find(|meta| meta.id == session)
                    .cloned()
                else {
                    return self.warn("The session no longer exists.");
                };
                let cloned = SessionMeta {
                    id: SessionId::random(),
                    title: format!("{} (clone)", original.title),
                    updated_at: self.tick(),
                    parent: Some(session),
                    ..original
                };
                let history = self.histories.get(&session).cloned().unwrap_or_default();
                self.sessions.push(cloned.clone());
                self.histories.insert(cloned.id, history.clone());
                let config = self.configs.get(&session).cloned().unwrap_or_else(|| {
                    self.capabilities
                        .iter()
                        .find(|(account, _)| *account == cloned.account)
                        .map(|(_, capabilities)| default_config(capabilities))
                        .unwrap_or_default()
                });
                self.configs.insert(cloned.id, config.clone());
                self.emit(EngineEvent::SessionUpserted(cloned.clone()));
                self.emit(EngineEvent::SessionConfig {
                    session: cloned.id,
                    config,
                });
                self.emit_history(cloned.id, history, true);
                if let Some(usage) = self.tokens.get(&session).cloned() {
                    self.tokens.insert(cloned.id, usage.clone());
                    self.emit(EngineEvent::TokenUsage {
                        session: cloned.id,
                        usage,
                    });
                }
            }
            EngineCommand::CreateSideSession { parent } => {
                let Some(original) = self.sessions.iter().find(|meta| meta.id == parent).cloned()
                else {
                    return self.warn("The parent session no longer exists.");
                };
                let side = SessionMeta {
                    id: SessionId::random(),
                    title: format!("Side: {}", original.title),
                    updated_at: self.tick(),
                    parent: Some(parent),
                    ..original
                };
                let history = vec![AgentEvent::StatusNote(format!(
                    "Side chat linked to {}",
                    original.title
                ))];
                self.sessions.push(side.clone());
                self.histories.insert(side.id, history.clone());
                self.emit(EngineEvent::SessionUpserted(side.clone()));
                self.emit_default_config(&side);
                self.emit_history(side.id, history, true);
            }
            EngineCommand::ChangeDirectory { session, cwd } => {
                self.update_session(session, |meta| meta.cwd = cwd.clone());
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Info,
                    text: format!("Working directory changed to {}.", cwd.display()),
                }));
            }
            EngineCommand::MoveSession { session, project } => {
                let Some(root) = self
                    .projects
                    .iter()
                    .find(|candidate| candidate.id == project)
                    .map(|project| project.root.clone())
                else {
                    return self.warn("The project no longer exists.");
                };
                self.update_session(session, |meta| {
                    meta.project = project;
                    meta.cwd = root.clone();
                    meta.branch = None;
                    meta.worktree = false;
                });
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Info,
                    text: format!("Chat moved to {}.", root.display()),
                }));
            }
            EngineCommand::SwitchAccount { session, account } => {
                let Some(original) = self
                    .sessions
                    .iter()
                    .find(|meta| meta.id == session)
                    .cloned()
                else {
                    return self.warn("The session no longer exists.");
                };
                let name = self.account_name(account);
                if original.account == account {
                    return self.emit(EngineEvent::Notice(Notice {
                        level: NoticeLevel::Info,
                        text: format!("Already using {name}."),
                    }));
                }
                let empty = self.histories.get(&session).is_none_or(Vec::is_empty);
                if empty && !self.turn_is_live(session) {
                    let updated_at = self.tick();
                    self.update_session(session, |meta| {
                        meta.account = account;
                        meta.updated_at = updated_at;
                    });
                    if let Some(updated) = self
                        .sessions
                        .iter()
                        .find(|meta| meta.id == session)
                        .cloned()
                    {
                        self.emit_default_config(&updated);
                    }
                    self.emit(EngineEvent::Notice(Notice {
                        level: NoticeLevel::Success,
                        text: format!("Switched account to {name}."),
                    }));
                } else {
                    let switched = SessionMeta {
                        id: SessionId::random(),
                        account,
                        title: NEW_SESSION_TITLE.into(),
                        updated_at: self.tick(),
                        parent: Some(session),
                        ..original
                    };
                    let history = vec![AgentEvent::StatusNote(format!(
                        "Switched account to {name} (previous chat kept in sidebar)"
                    ))];
                    self.sessions.push(switched.clone());
                    self.histories.insert(switched.id, history.clone());
                    self.emit(EngineEvent::SessionUpserted(switched.clone()));
                    self.emit_default_config(&switched);
                    self.emit_history(switched.id, history, true);
                    if let Some(goal) = self.goals.get(&session).cloned() {
                        self.goals.insert(switched.id, goal.clone());
                        self.emit(EngineEvent::SessionGoal {
                            session: switched.id,
                            goal: Some(goal),
                        });
                    }
                    self.emit(EngineEvent::Notice(Notice {
                        level: NoticeLevel::Success,
                        text: format!("Switched to {name} in this workspace."),
                    }));
                }
            }
            EngineCommand::SetGoal { session, goal } => {
                match &goal {
                    Some(g) => {
                        self.goals.insert(session, g.clone());
                    }
                    None => {
                        self.goals.remove(&session);
                    }
                }
                self.emit(EngineEvent::SessionGoal { session, goal });
            }
            EngineCommand::ImportSession {
                account,
                project,
                title,
                cwd,
                events,
                native_id: _,
                resume_context: _,
            } => {
                let session = SessionMeta {
                    id: SessionId::random(),
                    account,
                    project,
                    title,
                    cwd,
                    branch: Some("main".into()),
                    updated_at: self.tick(),
                    archived: false,
                    worktree: false,
                    parent: None,
                };
                self.sessions.push(session.clone());
                self.histories.insert(session.id, events.clone());
                self.emit(EngineEvent::SessionUpserted(session.clone()));
                self.emit_default_config(&session);
                self.emit_history(session.id, events, true);
            }
            EngineCommand::HandoffSession { .. } => {
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Warning,
                    text:
                        "Session handoff requires a Hyperlattice distributed daemon (demo engine)."
                            .into(),
                }));
            }
            EngineCommand::SignOut { .. } => {
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Info,
                    text: "Signed out of account (demo engine).".into(),
                }));
            }
            EngineCommand::RevertSession {
                session,
                turn,
                scope,
                ..
            } => {
                if let Some(history) = self.histories.get_mut(&session) {
                    *history = truncate_history(history, turn);
                }
                self.emit(EngineEvent::SessionReverted { session, turn });
                let label = match scope {
                    hl_core::RevertScope::ConversationAndCode => "conversation and code",
                    hl_core::RevertScope::ConversationOnly => "conversation",
                    hl_core::RevertScope::CodeOnly => "code",
                };
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Info,
                    text: format!("Rewound {label} to checkpoint {turn}."),
                }));
            }
            EngineCommand::ClearSession { session } => {
                self.histories.insert(session, Vec::new());
                self.tokens.remove(&session);
                self.emit(EngineEvent::SessionCleared { session });
                self.emit(EngineEvent::TokenUsage {
                    session,
                    usage: TokenUsage {
                        context_window: 200_000,
                        ..TokenUsage::default()
                    },
                });
            }
            EngineCommand::CompactSession {
                session,
                instructions,
            } => {
                if self.turn_is_live(session) {
                    self.enqueue_work(
                        session,
                        FakeQueuedWork::Compact {
                            id: TurnQueueId::random(),
                            instructions,
                        },
                    );
                } else {
                    self.compact_session(session, instructions);
                }
            }
            EngineCommand::RenameSession { session, title } => {
                self.update_session(session, |meta| meta.title = title);
            }
            EngineCommand::ArchiveSession { session } => {
                self.update_session(session, |meta| meta.archived = true);
            }
            EngineCommand::UnarchiveSession { session } => {
                self.update_session(session, |meta| meta.archived = false);
            }
            EngineCommand::DeleteSession { session } => {
                self.sessions.retain(|meta| meta.id != session);
                self.turns.remove(&session);
                self.turn_queues.remove(&session);
                self.histories.remove(&session);
                self.tokens.remove(&session);
                self.emit(EngineEvent::SessionRemoved(session));
            }
            EngineCommand::Prompt {
                session,
                text,
                attachments,
            } => {
                if self.turn_is_live(session) {
                    self.enqueue_prompt(session, TurnQueueId::random(), text, attachments.len());
                    return;
                }
                self.submit_prompt(session, text);
            }
            EngineCommand::QueuePrompt {
                session,
                id,
                text,
                attachments,
            } => {
                if self.turn_is_live(session) {
                    self.enqueue_prompt(session, id, text, attachments.len());
                } else {
                    self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                    self.submit_prompt(session, text);
                }
            }
            EngineCommand::RemoveQueuedPrompt { session, id } => {
                let removed = if let Some(queue) = self.turn_queues.get_mut(&session)
                    && let Some(index) = queue.iter().position(|work| work.id() == id)
                {
                    queue.remove(index);
                    if queue.is_empty() {
                        self.turn_queues.remove(&session);
                    }
                    true
                } else {
                    false
                };
                let change = if removed {
                    TurnQueueChange::Removed { id }
                } else {
                    TurnQueueChange::Settled { id }
                };
                self.emit_turn_queue_change(session, change);
            }
            EngineCommand::MoveQueuedPrompt {
                session,
                id,
                position,
            } => {
                if let Some(queue) = self.turn_queues.get_mut(&session)
                    && let Some(index) = queue.iter().position(|work| work.id() == id)
                    && let Some(work) = queue.remove(index)
                {
                    let position = position.min(queue.len());
                    queue.insert(position, work);
                    self.emit_turn_queue_change(session, TurnQueueChange::Moved { id, position });
                }
            }
            EngineCommand::EditQueuedPrompt {
                session,
                id,
                text,
                attachments,
            } => {
                if text.trim().is_empty() {
                    self.emit_turn_queue(session);
                    return;
                }
                let entry = {
                    let Some(queue) = self.turn_queues.get_mut(&session) else {
                        self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                        return;
                    };
                    let Some(work) = queue.iter_mut().find(|work| work.id() == id) else {
                        self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                        return;
                    };
                    let FakeQueuedWork::Prompt {
                        text: control,
                        attachment_count,
                        attachment_revision,
                        ..
                    } = work
                    else {
                        self.emit_turn_queue(session);
                        return;
                    };
                    let attachments_unchanged = attachments
                        .as_ref()
                        .is_none_or(|attachments| attachments.len() == *attachment_count);
                    if *control == text && attachments_unchanged {
                        return;
                    }
                    *control = text;
                    if let Some(attachments) = attachments {
                        *attachment_count = attachments.len();
                        *attachment_revision = attachment_revision.wrapping_add(1);
                    }
                    Self::queue_entry(work)
                };
                self.emit_turn_queue_change(session, TurnQueueChange::Enqueued { entry });
            }
            EngineCommand::SpliceQueuedPromptAttachments {
                session,
                id,
                text,
                start,
                remove,
                insert,
            } => {
                if text.as_ref().is_some_and(|text| text.trim().is_empty()) {
                    self.emit_turn_queue(session);
                    return;
                }
                if remove == 0 && insert.is_empty() && text.is_none() {
                    return;
                }
                let entry = {
                    let Some(queue) = self.turn_queues.get_mut(&session) else {
                        self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                        return;
                    };
                    let Some(work) = queue.iter_mut().find(|work| work.id() == id) else {
                        self.emit_turn_queue_change(session, TurnQueueChange::Settled { id });
                        return;
                    };
                    let FakeQueuedWork::Prompt {
                        text: control,
                        attachment_count,
                        attachment_revision,
                        ..
                    } = work
                    else {
                        self.emit_turn_queue(session);
                        return;
                    };
                    if start > *attachment_count || remove > *attachment_count - start {
                        self.emit_turn_queue(session);
                        return;
                    }
                    let text_unchanged = text.as_ref().is_none_or(|text| *control == *text);
                    if remove == 0 && insert.is_empty() && text_unchanged {
                        return;
                    }
                    if let Some(text) = text {
                        *control = text;
                    }
                    *attachment_count = *attachment_count - remove + insert.len();
                    if remove > 0 || !insert.is_empty() {
                        *attachment_revision = attachment_revision.wrapping_add(1);
                    }
                    Self::queue_entry(work)
                };
                self.emit_turn_queue_change(session, TurnQueueChange::Enqueued { entry });
            }
            EngineCommand::SteerQueuedPrompt { session, id } => {
                let text = {
                    let Some(queue) = self.turn_queues.get_mut(&session) else {
                        self.emit_turn_queue(session);
                        return;
                    };
                    if queue.front().is_none_or(|work| {
                        work.id() != id || !matches!(work, FakeQueuedWork::Prompt { .. })
                    }) {
                        self.emit_turn_queue(session);
                        return;
                    }
                    let text = queue.pop_front().and_then(|work| match work {
                        FakeQueuedWork::Prompt { text, .. } => Some(text),
                        _ => None,
                    });
                    if queue.is_empty() {
                        self.turn_queues.remove(&session);
                    }
                    text
                };
                let Some(text) = text else {
                    return;
                };
                self.emit_turn_queue_change(session, TurnQueueChange::Removed { id });
                if let Some(control) = self.turns.get(&session)
                    && !control.is_closed()
                {
                    let _ = control.send(Control::Steer(text));
                } else {
                    self.submit_prompt(session, text);
                }
            }
            EngineCommand::SteerTurn { session, text, .. } => {
                if let Some(control) = self.turns.get(&session)
                    && !control.is_closed()
                {
                    let _ = control.send(Control::Steer(text));
                    return;
                }
                self.bump_tokens(session, 1_400, 480);
                self.start_turn(session, Some(&text));
            }
            EngineCommand::StartReview { session, target } => {
                if self.turn_is_live(session) {
                    self.enqueue_work(
                        session,
                        FakeQueuedWork::Review {
                            id: TurnQueueId::random(),
                            target,
                        },
                    );
                } else {
                    self.start_review(session, target);
                }
            }
            EngineCommand::CancelTurn { session } => {
                if let Some(queue) = self.turn_queues.remove(&session) {
                    let entries = queue.iter().map(Self::queue_entry).collect();
                    self.emit(EngineEvent::TurnQueueCancelled { session, entries });
                }
                if let Some(control) = self.turns.get(&session) {
                    let _ = control.send(Control::Cancel);
                }
            }
            EngineCommand::RespondPermission {
                session, option, ..
            } => {
                if let Some(control) = self.turns.get(&session) {
                    let _ = control.send(Control::Permission(option.starts_with("allow")));
                }
            }
            EngineCommand::RespondQuestion {
                session, answers, ..
            } => {
                if let Some(control) = self.turns.get(&session) {
                    let _ = control.send(Control::Question(answers));
                }
            }
            EngineCommand::RespondPlan {
                session, decision, ..
            } => {
                if let Some(control) = self.turns.get(&session) {
                    let _ = control.send(Control::Plan(decision));
                }
            }
            EngineCommand::StopSubagent { session, subagent } => {
                self.emit(EngineEvent::Agent {
                    session,
                    event: AgentEvent::SubagentUpdate(SubagentInfo {
                        id: subagent,
                        title: "Subagent".into(),
                        kind: "task".into(),
                        status: ToolStatus::Failed,
                        summary: "Stopped by user".into(),
                    }),
                });
            }
            EngineCommand::SetSessionConfig { session, setting } => {
                let config = self.configs.entry(session).or_default();
                match setting {
                    SessionSetting::Model(value) => config.model = Some(value),
                    SessionSetting::Effort(value) => config.effort = Some(value),
                    SessionSetting::Mode(value) => config.mode = Some(value),
                    SessionSetting::Permission(value) => config.permission = Some(value),
                    SessionSetting::Fast(value) => config.fast = value,
                }
                let config = config.clone();
                self.emit(EngineEvent::SessionConfig { session, config });
            }
            EngineCommand::RefreshTokenSpend { .. } => {
                self.emit(EngineEvent::TokenSpendComplete);
            }
            EngineCommand::RefreshUsage { account } => {
                for (id, state) in &mut self.usage {
                    if account.is_some_and(|wanted| wanted != *id) {
                        continue;
                    }
                    if let UsageState::Stale { windows, .. } = state {
                        *state = UsageState::Fresh(std::mem::take(windows));
                    }
                    let _ = self.events.send(EngineEvent::Usage {
                        account: *id,
                        state: state.clone(),
                    });
                }
            }
            EngineCommand::RefreshMcp { account } => {
                for (&id, servers) in &self.mcp {
                    if account.is_some_and(|wanted| wanted != id) {
                        continue;
                    }
                    self.emit(EngineEvent::McpStatus {
                        account: id,
                        servers: servers.clone(),
                    });
                }
            }
            EngineCommand::ReconnectMcp { account, server } => {
                if let Some(servers) = self.mcp.get_mut(&account) {
                    if let Some(entry) = servers.iter_mut().find(|item| item.name == server) {
                        entry.state = McpState::Connected;
                    }
                    let updated = servers.clone();
                    self.emit(EngineEvent::McpStatus {
                        account,
                        servers: updated,
                    });
                    self.emit(EngineEvent::Notice(Notice {
                        level: NoticeLevel::Success,
                        text: format!("Reconnected MCP server {server}."),
                    }));
                }
            }
            EngineCommand::AddAccount {
                provider,
                label,
                method,
                value,
            } => {
                let label = label.trim();
                let label = if label.is_empty() {
                    format!("extra {}", self.accounts.len() + 1)
                } else {
                    label.to_owned()
                };
                let id = AccountId::random();
                let profile = match method {
                    hl_core::LoginMethod::Token => hl_core::Profile::ApiKey {
                        secret_ref: format!("{}-{}", provider.slug(), label.to_lowercase()),
                    },
                    hl_core::LoginMethod::Folder => hl_core::Profile::Isolated(PathBuf::from(
                        value.as_deref().unwrap_or("/profile"),
                    )),
                    _ => hl_core::Profile::Isolated(PathBuf::from(format!(
                        "accounts/{}-{}",
                        provider.slug(),
                        label.to_lowercase()
                    ))),
                };
                let account = hl_core::Account {
                    id,
                    provider,
                    label: label.clone(),
                    identity: Some(hl_core::Identity {
                        email: if method == hl_core::LoginMethod::Token {
                            "API key".into()
                        } else {
                            format!("{label}@example.com")
                        },
                        plan: Some(match method {
                            hl_core::LoginMethod::Token => "API".into(),
                            hl_core::LoginMethod::Acp => "ACP".into(),
                            _ => "Pro".into(),
                        }),
                    }),
                    profile,
                    login: provider.login_methods().to_vec(),
                    removable: true,
                };
                let caps = self
                    .capabilities
                    .iter()
                    .find_map(|(existing_id, caps)| {
                        self.accounts
                            .iter()
                            .find(|a| a.id == *existing_id && a.provider == provider)
                            .map(|_| caps.clone())
                    })
                    .unwrap_or_default();
                let usage = if method == hl_core::LoginMethod::Token {
                    UsageState::Unavailable("Connected · API key".into())
                } else {
                    UsageState::Fresh(vec![hl_core::UsageWindow {
                        label: "5h".into(),
                        used_pct: 4.0,
                        resets_at: Some(self.now + ChronoDuration::hours(5)),
                    }])
                };
                let supports_prompt_suggestions = matches!(
                    provider,
                    hl_core::ProviderId::Claude | hl_core::ProviderId::Codex
                );
                let display = account.display_name();
                self.accounts.push(account.clone());
                self.capabilities.push((id, caps.clone()));
                self.usage.push((id, usage.clone()));
                if supports_prompt_suggestions {
                    self.prompt_suggestion_accounts.push(id);
                }
                self.emit(EngineEvent::AccountUpserted(account));
                self.emit(EngineEvent::Capabilities {
                    account: id,
                    capabilities: caps,
                });
                if supports_prompt_suggestions {
                    self.emit(EngineEvent::PromptSuggestionSupport {
                        account: id,
                        supported: true,
                    });
                }
                self.emit(EngineEvent::Usage {
                    account: id,
                    state: usage,
                });
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Success,
                    text: format!("{display} connected via {}.", method.short_label()),
                }));
            }
            EngineCommand::RemoveAccount { account } => {
                let name = self.account_name(account);
                let before = self.accounts.len();
                self.accounts.retain(|a| !(a.id == account && a.removable));
                if self.accounts.len() < before {
                    self.capabilities.retain(|(id, _)| *id != account);
                    self.prompt_suggestion_accounts.retain(|id| *id != account);
                    self.usage.retain(|(id, _)| *id != account);
                    self.emit(EngineEvent::AccountRemoved(account));
                    self.emit(EngineEvent::Notice(Notice {
                        level: NoticeLevel::Success,
                        text: format!("Removed {name}."),
                    }));
                } else {
                    self.emit(EngineEvent::Notice(Notice {
                        level: NoticeLevel::Info,
                        text: format!("{name} cannot be removed."),
                    }));
                }
            }
            EngineCommand::SignIn {
                account, method, ..
            } => {
                let name = self.account_name(account);
                self.emit(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Success,
                    text: format!("{name} connected via {}.", method.short_label()),
                }));
            }
            EngineCommand::SearchHistory { query, limit } => {
                let hits = search_fake_histories(&self.sessions, &self.histories, &query, limit);
                self.emit(EngineEvent::HistorySearch { query, hits });
            }
            EngineCommand::LoadHistory { session } => {
                if self.sessions.iter().any(|meta| meta.id == session) {
                    let events = self.histories.get(&session).cloned().unwrap_or_default();
                    self.emit_history(session, events, false);
                }
            }
            EngineCommand::SyncFrom {
                session,
                after,
                limit,
                complete,
                ..
            } => {
                if self.sessions.iter().any(|meta| meta.id == session) {
                    let history = self.histories.get(&session).cloned().unwrap_or_default();
                    let valid = after.seq as usize <= history.len()
                        && history_cursor(&history, after.seq as usize) == after.hash;
                    let base = if valid { after.seq as usize } else { 0 };
                    let end = if valid && limit > 0 {
                        (base + limit as usize).min(history.len())
                    } else {
                        history.len()
                    };
                    let events = history[base..end].to_vec();
                    let cursor_hash = history_cursor(&history, end);
                    self.emit(EngineEvent::History {
                        session,
                        events,
                        complete,
                        base_seq: base as u64,
                        next_seq: end as u64,
                        cursor_hash,
                        reset: !valid,
                        speculative_tail: false,
                        has_more: valid && end < history.len(),
                    });
                }
            }
            EngineCommand::SyncBefore {
                session,
                before_seq,
                after,
                limit,
                complete,
                ..
            } => {
                if self.sessions.iter().any(|meta| meta.id == session) {
                    let history = self.histories.get(&session).cloned().unwrap_or_default();
                    let valid = after.seq as usize <= history.len()
                        && history_cursor(&history, after.seq as usize) == after.hash;
                    let end = if valid {
                        (before_seq as usize).min(after.seq as usize)
                    } else {
                        0
                    };
                    let start = end.saturating_sub((limit as usize).max(1));
                    self.emit(EngineEvent::History {
                        session,
                        events: history[start..end].to_vec(),
                        complete: complete || start == 0,
                        base_seq: start as u64,
                        next_seq: after.seq,
                        cursor_hash: if valid {
                            after.hash
                        } else {
                            history_cursor(&history, 0)
                        },
                        reset: !valid,
                        speculative_tail: false,
                        has_more: false,
                    });
                }
            }
            EngineCommand::LoadHistoryComplete { session }
            | EngineCommand::LoadHistoryUncached { session, .. } => {
                if self.sessions.iter().any(|meta| meta.id == session) {
                    let events = self.histories.get(&session).cloned().unwrap_or_default();
                    self.emit_history(session, events, true);
                }
            }
            EngineCommand::LoadHistoryBatch { sessions, .. } => {
                for session in sessions {
                    if self.sessions.iter().any(|meta| meta.id == session) {
                        let events = self.histories.get(&session).cloned().unwrap_or_default();
                        self.emit_history(session, events, true);
                    }
                }
            }
            EngineCommand::LoadHistoryPrefilter { session, .. } => {
                if self.sessions.iter().any(|meta| meta.id == session) {
                    let events = self.histories.get(&session).cloned().unwrap_or_default();
                    self.emit_history(session, events, false);
                }
            }
            EngineCommand::CountHistoryBatch {
                sessions, query, ..
            } => {
                let counts = sessions
                    .into_iter()
                    .filter(|session| self.sessions.iter().any(|meta| meta.id == *session))
                    .map(|session| {
                        let matches = self
                            .histories
                            .get(&session)
                            .into_iter()
                            .flatten()
                            .filter(|event| event_matches_search(event, &query))
                            .count();
                        (session, matches)
                    })
                    .collect();
                self.emit(EngineEvent::HistoryMatchCounts {
                    counts,
                    errors: Vec::new(),
                });
            }
            EngineCommand::RefreshPromptCommands { .. }
            | EngineCommand::OpenInCli { .. }
            | EngineCommand::LaunchEnded { .. }
            | EngineCommand::Shutdown => {}
        }
    }

    fn update_session(&mut self, session: SessionId, change: impl FnOnce(&mut SessionMeta)) {
        if let Some(meta) = self.sessions.iter_mut().find(|meta| meta.id == session) {
            change(meta);
            let meta = meta.clone();
            self.emit(EngineEvent::SessionUpserted(meta));
        }
    }

    fn warn(&self, text: &str) {
        self.emit(EngineEvent::Notice(Notice {
            level: NoticeLevel::Warning,
            text: text.into(),
        }));
    }
}

fn truncate_history(events: &[AgentEvent], turn: usize) -> Vec<AgentEvent> {
    let mut seen = 0;
    let mut end = events.len();
    for (index, event) in events.iter().enumerate() {
        if matches!(event, AgentEvent::UserMessage(_)) {
            if seen == turn {
                end = index;
                break;
            }
            seen += 1;
        }
    }
    events[..end].to_vec()
}

const NEW_SESSION_TITLE: &str = "New session";

fn title_from_prompt(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default().trim();
    let title: String = line.chars().take(40).collect();
    if title.is_empty() {
        NEW_SESSION_TITLE.into()
    } else {
        title
    }
}

struct Turn {
    session: SessionId,
    events: mpsc::UnboundedSender<EngineEvent>,
    finished: mpsc::UnboundedSender<SessionId>,
    control: mpsc::UnboundedReceiver<Control>,
    lead: Vec<AgentEvent>,
    parked: bool,
    number: u32,
    step_delay: Duration,
    next_prompt: Option<String>,
}

impl Drop for Turn {
    fn drop(&mut self) {
        let _ = self.finished.send(self.session);
    }
}

impl Turn {
    fn agent(&self, event: AgentEvent) {
        let _ = self.events.send(EngineEvent::Agent {
            session: self.session,
            event,
        });
    }

    fn status(&self, status: SessionStatus) {
        let _ = self.events.send(EngineEvent::SessionStatus {
            session: self.session,
            status,
        });
    }

    fn cancelled(&self) {
        self.agent(AgentEvent::TurnEnded(StopReason::Cancelled));
        self.status(SessionStatus::Idle);
    }

    async fn pause(&mut self) -> Option<String> {
        tokio::select! {
            biased;
            message = self.control.recv() => match message {
                Some(Control::Steer(text)) => Some(text),
                Some(Control::Cancel) | None => {
                    self.cancelled();
                    None
                }
                _ => Some(String::new()),
            },
            _ = tokio::time::sleep(self.step_delay) => Some(String::new()),
        }
    }

    async fn wait_control(&mut self) -> Option<Control> {
        match self.control.recv().await {
            Some(Control::Cancel) | None => None,
            other => other,
        }
    }
}

enum WaitKind {
    None,
    Permission,
    Question,
    Plan,
}

async fn play_turn(mut turn: Turn) {
    let mut wait = if turn.parked {
        WaitKind::Permission
    } else {
        WaitKind::None
    };
    let mut completed_cleanly = false;
    if !turn.parked {
        turn.status(SessionStatus::Running);
    }
    for event in std::mem::take(&mut turn.lead) {
        match turn.pause().await {
            None => return,
            Some(steer) if !steer.is_empty() => {
                turn.agent(AgentEvent::StatusNote(format!("Steered: {steer}")));
            }
            Some(_) => {}
        }
        let failed = matches!(event, AgentEvent::Error(_));
        match &event {
            AgentEvent::TurnEnded(StopReason::EndTurn) => completed_cleanly = true,
            AgentEvent::TurnEnded(_) | AgentEvent::Error(_) => completed_cleanly = false,
            _ => {}
        }
        wait = match &event {
            AgentEvent::PermissionRequest { .. } => WaitKind::Permission,
            AgentEvent::QuestionRequest { .. } => WaitKind::Question,
            AgentEvent::PlanProposal(_) => WaitKind::Plan,
            _ => WaitKind::None,
        };
        turn.agent(event);
        if failed {
            return turn.status(SessionStatus::Failed);
        }
    }
    match wait {
        WaitKind::Permission => {
            turn.status(SessionStatus::WaitingPermission);
            let Some(Control::Permission(allowed)) = turn.wait_control().await else {
                return turn.cancelled();
            };
            turn.status(SessionStatus::Running);
            for event in after_permission(allowed, turn.number) {
                if turn.pause().await.is_none() {
                    return;
                }
                if matches!(event, AgentEvent::TurnEnded(StopReason::EndTurn)) {
                    completed_cleanly = true;
                }
                turn.agent(event);
            }
        }
        WaitKind::Question => {
            turn.status(SessionStatus::WaitingPermission);
            let Some(Control::Question(answers)) = turn.wait_control().await else {
                return turn.cancelled();
            };
            turn.status(SessionStatus::Running);
            for event in after_question(&answers) {
                if turn.pause().await.is_none() {
                    return;
                }
                if matches!(event, AgentEvent::TurnEnded(StopReason::EndTurn)) {
                    completed_cleanly = true;
                }
                turn.agent(event);
            }
        }
        WaitKind::Plan => {
            turn.status(SessionStatus::WaitingPermission);
            let Some(Control::Plan(decision)) = turn.wait_control().await else {
                return turn.cancelled();
            };
            turn.status(SessionStatus::Running);
            for event in after_plan(&decision) {
                if turn.pause().await.is_none() {
                    return;
                }
                if matches!(event, AgentEvent::TurnEnded(StopReason::EndTurn)) {
                    completed_cleanly = true;
                }
                turn.agent(event);
            }
        }
        WaitKind::None => {}
    }
    turn.status(SessionStatus::Idle);
    if completed_cleanly && let Some(suggestion) = turn.next_prompt.take() {
        let _ = turn.events.send(EngineEvent::PromptSuggestion {
            session: turn.session,
            suggestion: Some(suggestion),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::ProviderId;

    fn options() -> FakeOptions {
        FakeOptions {
            now: DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            step_delay: Duration::ZERO,
            fixture_root: None,
        }
    }

    async fn next_matching(
        engine: &mut EngineHandle,
        mut matches: impl FnMut(&EngineEvent) -> bool,
    ) -> EngineEvent {
        let wait = async {
            loop {
                let event = engine.events.recv().await.expect("engine stopped");
                if matches(&event) {
                    return event;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .expect("no matching event within 5 seconds")
    }

    #[test]
    fn fixture_has_two_accounts_for_one_provider() {
        let fixture = fixture(options().now);
        let codex = fixture
            .snapshot
            .accounts
            .iter()
            .filter(|account| account.provider == ProviderId::Codex)
            .count();
        assert_eq!(codex, 2);
        assert!(fixture.snapshot.sessions.iter().all(|session| {
            fixture
                .snapshot
                .accounts
                .iter()
                .any(|a| a.id == session.account)
        }));
    }

    #[tokio::test]
    async fn sync_from_validates_fake_history_cursors() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let session = snapshot.sessions[0].id;
        while engine.events.try_recv().is_ok() {}
        engine
            .commands
            .send(EngineCommand::LoadHistory { session })
            .unwrap();
        let EngineEvent::History {
            next_seq,
            cursor_hash,
            ..
        } = next_matching(
            &mut engine,
            |event| matches!(event, EngineEvent::History { session: got, .. } if *got == session),
        )
        .await
        else {
            unreachable!()
        };
        assert_ne!(cursor_hash, 0);

        engine
            .commands
            .send(EngineCommand::SyncFrom {
                session,
                after: hl_core::HistoryCursor {
                    seq: next_seq,
                    hash: cursor_hash,
                },
                limit: 0,
                tool_content: true,
                complete: false,
            })
            .unwrap();
        assert!(matches!(
            next_matching(&mut engine, |event| {
                matches!(event, EngineEvent::History { session: got, .. } if *got == session)
            })
            .await,
            EngineEvent::History {
                events,
                reset: false,
                ..
            } if events.is_empty()
        ));

        engine
            .commands
            .send(EngineCommand::SyncFrom {
                session,
                after: hl_core::HistoryCursor {
                    seq: next_seq,
                    hash: cursor_hash ^ 1,
                },
                limit: 0,
                tool_content: true,
                complete: false,
            })
            .unwrap();
        assert!(matches!(
            next_matching(&mut engine, |event| {
                matches!(event, EngineEvent::History { session: got, .. } if *got == session)
            })
            .await,
            EngineEvent::History { reset: true, .. }
        ));
    }

    #[tokio::test]
    async fn prompt_streams_until_permission_then_finishes_when_allowed() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let account = snapshot.accounts[0].id;
        let project = snapshot.projects[0].id;
        engine
            .commands
            .send(EngineCommand::CreateSession { account, project })
            .unwrap();
        let EngineEvent::SessionUpserted(session) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::SessionUpserted(meta) if meta.title == NEW_SESSION_TITLE)
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: session.id,
                text: "add retry".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let request = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Agent { session: id, event: AgentEvent::PermissionRequest { .. } } if *id == session.id)
        })
        .await;
        let EngineEvent::Agent {
            event: AgentEvent::PermissionRequest { id, options, .. },
            ..
        } = request
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::RespondPermission {
                session: session.id,
                request: id,
                option: options[0].id.clone(),
            })
            .unwrap();
        next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Agent { session: id, event: AgentEvent::TurnEnded(StopReason::EndTurn) } if *id == session.id)
        })
        .await;
        next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::SessionStatus { session: id, status: SessionStatus::Idle } if *id == session.id)
        })
        .await;
    }

    #[tokio::test]
    async fn queued_compact_work_continues_into_the_next_shared_prompt() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: snapshot.accounts[0].id,
                project: snapshot.projects[0].id,
            })
            .unwrap();
        let EngineEvent::SessionUpserted(session) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::SessionUpserted(meta) if meta.title == NEW_SESSION_TITLE)
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: session.id,
                text: "add retry".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let request = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Agent { session: id, event: AgentEvent::PermissionRequest { .. } } if *id == session.id)
        })
        .await;
        let EngineEvent::Agent {
            event: AgentEvent::PermissionRequest { id, options, .. },
            ..
        } = request
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::CompactSession {
                session: session.id,
                instructions: Some("queue ordering".into()),
            })
            .unwrap();
        engine
            .commands
            .send(EngineCommand::QueuePrompt {
                session: session.id,
                id: TurnQueueId::from_u128(1201),
                text: "after compact".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        engine
            .commands
            .send(EngineCommand::RespondPermission {
                session: session.id,
                request: id,
                option: options[0].id.clone(),
            })
            .unwrap();

        next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::Agent {
                    session: id,
                    event: AgentEvent::UserMessage(text)
                } if *id == session.id && text == "after compact"
            )
        })
        .await;
    }

    #[tokio::test]
    async fn cancel_ends_a_turn_that_waits_for_permission() {
        let mut engine = spawn(options());
        let waiting = fixture(options().now).waiting;
        engine
            .commands
            .send(EngineCommand::CancelTurn { session: waiting })
            .unwrap();
        next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Agent { session, event: AgentEvent::TurnEnded(StopReason::Cancelled) } if *session == waiting)
        })
        .await;
    }

    #[tokio::test]
    async fn a_prompt_that_mentions_fail_ends_in_a_failed_session() {
        let mut engine = spawn(options());
        let session = fixture(options().now).snapshot.sessions[1].id;
        engine
            .commands
            .send(EngineCommand::Prompt {
                session,
                text: "make it fail".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::SessionStatus { session: id, status: SessionStatus::Failed } if *id == session)
        })
        .await;
    }

    #[tokio::test]
    async fn fork_compact_review_question_and_plan_flows_work_in_fake_engine() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let session = snapshot.sessions[1].id;

        engine
            .commands
            .send(EngineCommand::ForkSession {
                session,
                at_turn: None,
            })
            .unwrap();
        let EngineEvent::SessionUpserted(forked) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::SessionUpserted(meta) if meta.title.ends_with("(fork)"))
        })
        .await
        else {
            unreachable!()
        };
        assert_ne!(forked.id, session);

        engine
            .commands
            .send(EngineCommand::CompactSession {
                session: forked.id,
                instructions: Some("auth".into()),
            })
            .unwrap();
        next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::Agent {
                    session: id,
                    event: AgentEvent::Compacted { .. }
                } if *id == forked.id
            )
        })
        .await;

        engine
            .commands
            .send(EngineCommand::Prompt {
                session: forked.id,
                text: "ask me a question".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let EngineEvent::Agent {
            event: AgentEvent::QuestionRequest { id, .. },
            ..
        } = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::Agent {
                    session: sid,
                    event: AgentEvent::QuestionRequest { .. }
                } if *sid == forked.id
            )
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::RespondQuestion {
                session: forked.id,
                request: id,
                answers: vec![("Strategy".into(), "Exponential backoff".into())].into(),
            })
            .unwrap();
        next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::SessionStatus {
                    session: sid,
                    status: SessionStatus::Idle
                } if *sid == forked.id
            )
        })
        .await;

        engine
            .commands
            .send(EngineCommand::Prompt {
                session: forked.id,
                text: "propose plan".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let EngineEvent::Agent {
            event: AgentEvent::PlanProposal(proposal),
            ..
        } = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::Agent {
                    session: sid,
                    event: AgentEvent::PlanProposal(_)
                } if *sid == forked.id
            )
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::RespondPlan {
                session: forked.id,
                request: proposal.id,
                decision: PlanDecision::Approve,
            })
            .unwrap();
        next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::SessionStatus {
                    session: sid,
                    status: SessionStatus::Idle
                } if *sid == forked.id
            )
        })
        .await;
    }

    #[tokio::test]
    async fn search_history_matches_fixture_transcripts() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let target = snapshot
            .sessions
            .iter()
            .find(|session| session.title == "perf-pass")
            .expect("perf-pass session")
            .id;

        engine
            .commands
            .send(EngineCommand::SearchHistory {
                query: "slow allocations".into(),
                limit: 10,
            })
            .unwrap();
        let EngineEvent::HistorySearch { hits, .. } = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::HistorySearch { .. })
        })
        .await
        else {
            unreachable!()
        };
        assert!(
            hits.iter()
                .any(|hit| hit.session == target && hit.snippet.is_some()),
            "{hits:?}"
        );
    }

    #[tokio::test]
    async fn moving_a_session_switches_it_to_the_project_workspace() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let session = snapshot.sessions[0].id;
        let project = snapshot
            .projects
            .iter()
            .find(|project| project.id != snapshot.sessions[0].project)
            .expect("a second project")
            .clone();

        engine
            .commands
            .send(EngineCommand::MoveSession {
                session,
                project: project.id,
            })
            .unwrap();
        let EngineEvent::SessionUpserted(updated) = next_matching(
            &mut engine,
            |event| matches!(event, EngineEvent::SessionUpserted(meta) if meta.id == session),
        )
        .await
        else {
            unreachable!()
        };
        assert_eq!(updated.project, project.id);
        assert_eq!(updated.cwd, project.root);
        assert_eq!(updated.branch, None);
        assert!(!updated.worktree);
    }

    #[tokio::test]
    async fn switch_account_updates_empty_session_in_place_and_spawns_linked_for_active_history() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let claude = snapshot.accounts[0].id;
        let codex_personal = snapshot.accounts[2].id;
        let workspace = snapshot
            .sessions
            .iter()
            .find(|s| s.title == "Workspace")
            .unwrap()
            .id;
        let with_history = snapshot
            .sessions
            .iter()
            .find(|s| s.title == "refactor-db")
            .unwrap()
            .id;

        engine
            .commands
            .send(EngineCommand::SwitchAccount {
                session: workspace,
                account: claude,
            })
            .unwrap();
        let EngineEvent::SessionUpserted(updated) = next_matching(
            &mut engine,
            |event| matches!(event, EngineEvent::SessionUpserted(meta) if meta.id == workspace),
        )
        .await
        else {
            unreachable!()
        };
        assert_eq!(updated.account, claude);

        engine
            .commands
            .send(EngineCommand::SwitchAccount {
                session: with_history,
                account: codex_personal,
            })
            .unwrap();
        let EngineEvent::SessionUpserted(switched) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::SessionUpserted(meta) if meta.parent == Some(with_history))
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!(switched.account, codex_personal);
        assert_ne!(switched.id, with_history);
    }

    #[tokio::test]
    async fn prompt_suggestion_emitted_only_for_supported_providers_after_clean_turn() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let claude_session = snapshot
            .sessions
            .iter()
            .find(|s| s.title == "refactor-db")
            .unwrap()
            .id;
        let devin_session = snapshot
            .sessions
            .iter()
            .find(|s| s.title == "tui-plan")
            .unwrap()
            .id;

        engine
            .commands
            .send(EngineCommand::Prompt {
                session: claude_session,
                text: "summarize the retry logic".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let EngineEvent::Agent {
            event: AgentEvent::PermissionRequest { id, options, .. },
            ..
        } = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::PermissionRequest { .. },
                } if *session == claude_session
            )
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::RespondPermission {
                session: claude_session,
                request: id,
                option: options[0].id.clone(),
            })
            .unwrap();
        let EngineEvent::PromptSuggestion {
            session,
            suggestion,
        } = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::PromptSuggestion {
                    session,
                    suggestion: Some(_),
                } if *session == claude_session
            )
        })
        .await
        else {
            unreachable!()
        };
        assert_eq!(session, claude_session);
        assert_eq!(
            suggestion.as_deref(),
            Some("Add a regression test for the retry backoff")
        );

        engine
            .commands
            .send(EngineCommand::Prompt {
                session: devin_session,
                text: "check ci logs".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let EngineEvent::Agent {
            event: AgentEvent::PermissionRequest { id, options, .. },
            ..
        } = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::PermissionRequest { .. },
                } if *session == devin_session
            )
        })
        .await
        else {
            unreachable!()
        };
        engine
            .commands
            .send(EngineCommand::RespondPermission {
                session: devin_session,
                request: id,
                option: options[0].id.clone(),
            })
            .unwrap();
        let _ = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::Idle,
                } if *session == devin_session
            )
        })
        .await;
        let unexpected = tokio::time::timeout(Duration::from_millis(50), async {
            loop {
                let event = engine.events.recv().await?;
                if matches!(
                    event,
                    EngineEvent::PromptSuggestion { session, .. } if session == devin_session
                ) {
                    return Some(event);
                }
            }
        })
        .await;
        assert!(
            unexpected.is_err(),
            "unsupported provider must not emit prompt suggestions"
        );
    }

    #[tokio::test]
    async fn prompt_suggestion_skipped_on_failed_or_cancelled_turn() {
        let mut engine = spawn(options());
        let EngineEvent::Snapshot(snapshot) = next_matching(&mut engine, |event| {
            matches!(event, EngineEvent::Snapshot(_))
        })
        .await
        else {
            unreachable!()
        };
        let claude_session = snapshot
            .sessions
            .iter()
            .find(|s| s.title == "refactor-db")
            .unwrap()
            .id;

        engine
            .commands
            .send(EngineCommand::Prompt {
                session: claude_session,
                text: "please fail this turn".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let _ = next_matching(&mut engine, |event| {
            matches!(
                event,
                EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::Failed,
                } if *session == claude_session
            )
        })
        .await;
        let unexpected = tokio::time::timeout(Duration::from_millis(50), async {
            loop {
                let event = engine.events.recv().await?;
                if matches!(
                    event,
                    EngineEvent::PromptSuggestion {
                        session,
                        suggestion: Some(_),
                    } if session == claude_session
                ) {
                    return Some(event);
                }
            }
        })
        .await;
        assert!(
            unexpected.is_err(),
            "failed turn must not emit a prompt suggestion"
        );
    }
}

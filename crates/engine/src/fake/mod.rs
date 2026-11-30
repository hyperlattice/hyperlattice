mod fixture;
mod script;

pub use fixture::{Fixture, default_config, fixture};
pub use script::{after_permission, turn_events};

use crate::EngineHandle;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hl_core::{
    AgentEvent, Capabilities, EngineCommand, EngineEvent, Notice, NoticeLevel, Project, ProjectId,
    SessionConfig, SessionId, SessionMeta, SessionSetting, SessionStatus, StopReason, UsageState,
};
use std::collections::HashMap;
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
}

struct World {
    now: DateTime<Utc>,
    step_delay: Duration,
    events: mpsc::UnboundedSender<EngineEvent>,
    projects: Vec<Project>,
    sessions: Vec<SessionMeta>,
    configs: HashMap<SessionId, SessionConfig>,
    capabilities: Vec<(hl_core::AccountId, Capabilities)>,
    usage: Vec<(hl_core::AccountId, UsageState)>,
    turns: HashMap<SessionId, mpsc::UnboundedSender<Control>>,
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
    let mut world = World {
        now: options.now,
        step_delay: options.step_delay,
        events,
        projects: fixture.snapshot.projects.clone(),
        sessions: fixture.snapshot.sessions.clone(),
        configs: HashMap::new(),
        capabilities: fixture.snapshot.capabilities.clone(),
        usage: fixture.snapshot.usage.clone(),
        turns: HashMap::new(),
        counter: 0,
    };
    for event in fixture.startup_events() {
        if let EngineEvent::SessionConfig { session, config } = &event {
            world.configs.insert(*session, config.clone());
        }
        world.emit(event);
    }
    world.start_turn(waiting, None);
    world.start_turn(streaming, Some("profile the request path"));

    while let Some(command) = commands.recv().await {
        if command == EngineCommand::Shutdown {
            break;
        }
        world.handle(command);
    }
}

impl World {
    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn tick(&mut self) -> DateTime<Utc> {
        self.counter += 1;
        self.now + ChronoDuration::seconds(i64::from(self.counter))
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

    fn start_turn(&mut self, session: SessionId, prompt: Option<&str>) {
        let (control_tx, control_rx) = mpsc::unbounded_channel();
        self.turns.insert(session, control_tx);
        let (number, lead) = match prompt {
            Some(prompt) => {
                self.counter += 1;
                (self.counter, turn_events(prompt, self.counter))
            }
            None => (0, Vec::new()),
        };
        tokio::spawn(play_turn(Turn {
            session,
            events: self.events.clone(),
            control: control_rx,
            lead,
            parked: prompt.is_none(),
            number,
            step_delay: self.step_delay,
        }));
    }

    fn handle(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::AddProject { root } => {
                let name = root
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| root.to_string_lossy().into_owned());
                let project = Project {
                    id: ProjectId::random(),
                    root,
                    name,
                };
                self.projects.push(project.clone());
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
                    cwd: root,
                    branch: Some("main".into()),
                    updated_at: self.tick(),
                    archived: false,
                };
                self.sessions.push(session.clone());
                self.emit(EngineEvent::SessionUpserted(session.clone()));
                self.emit_default_config(&session);
            }
            EngineCommand::RenameSession { session, title } => {
                self.update_session(session, |meta| meta.title = title);
            }
            EngineCommand::ArchiveSession { session } => {
                self.update_session(session, |meta| meta.archived = true);
            }
            EngineCommand::DeleteSession { session } => {
                self.sessions.retain(|meta| meta.id != session);
                self.turns.remove(&session);
                self.emit(EngineEvent::SessionRemoved(session));
            }
            EngineCommand::Prompt { session, text, .. } => {
                if self.turn_is_live(session) {
                    return self.warn("A turn is already running in this session.");
                }
                let updated_at = self.tick();
                self.update_session(session, |meta| {
                    meta.updated_at = updated_at;
                    if meta.title == NEW_SESSION_TITLE {
                        meta.title = title_from_prompt(&text);
                    }
                });
                self.start_turn(session, Some(&text));
            }
            EngineCommand::CancelTurn { session } => {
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
            EngineCommand::SetSessionConfig { session, setting } => {
                let config = self.configs.entry(session).or_default();
                match setting {
                    SessionSetting::Model(value) => config.model = Some(value),
                    SessionSetting::Effort(value) => config.effort = Some(value),
                    SessionSetting::Mode(value) => config.mode = Some(value),
                    SessionSetting::Permission(value) => config.permission = Some(value),
                }
                let config = config.clone();
                self.emit(EngineEvent::SessionConfig { session, config });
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
            EngineCommand::Shutdown => {}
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
    control: mpsc::UnboundedReceiver<Control>,
    lead: Vec<AgentEvent>,
    parked: bool,
    number: u32,
    step_delay: Duration,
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

    async fn pause(&mut self) -> bool {
        tokio::select! {
            biased;
            message = self.control.recv() => matches!(message, Some(Control::Cancel) | None),
            _ = tokio::time::sleep(self.step_delay) => false,
        }
    }

    async fn permission(&mut self) -> Option<bool> {
        match self.control.recv().await {
            Some(Control::Permission(allowed)) => Some(allowed),
            Some(Control::Cancel) | None => None,
        }
    }
}

async fn play_turn(mut turn: Turn) {
    let mut waiting = turn.parked;
    if !waiting {
        turn.status(SessionStatus::Running);
    }
    for event in std::mem::take(&mut turn.lead) {
        if turn.pause().await {
            return turn.cancelled();
        }
        let failed = matches!(event, AgentEvent::Error(_));
        waiting = matches!(event, AgentEvent::PermissionRequest { .. });
        turn.agent(event);
        if failed {
            return turn.status(SessionStatus::Failed);
        }
    }
    if waiting {
        turn.status(SessionStatus::WaitingPermission);
        let Some(allowed) = turn.permission().await else {
            return turn.cancelled();
        };
        turn.status(SessionStatus::Running);
        for event in after_permission(allowed, turn.number) {
            if turn.pause().await {
                return turn.cancelled();
            }
            turn.agent(event);
        }
    }
    turn.status(SessionStatus::Idle);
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
}

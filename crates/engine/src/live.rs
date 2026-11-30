use crate::EngineHandle;
use crate::accounts::{self, Failure, Profiles, Reading};
use crate::history::{self, Found, Source, Stores};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hl_core::{
    AccountSlot, AgentEvent, Capabilities, EngineCommand, EngineEvent, LoginMethod,
    McpServerStatus, McpState, ModeInfo, ModelInfo, NativeLaunch, Notice, NoticeLevel, Project,
    ProjectId, ProviderId, ReviewTarget, SessionConfig, SessionId, SessionMeta, SessionSetting,
    SessionStatus, SlashCommand, Snapshot, UsageState,
};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::{Instant, interval_at};

const REFRESH_INTERVAL: Duration = Duration::from_secs(300);
const DRAFT_TITLE: &str = "New chat";
const OWNERS_FILE: &str = "session-owners.toml";
const DEVIN_BACKUP: &str = "credentials.hyperlattice-backup.toml";

pub struct LiveOptions {
    pub data: PathBuf,
    pub adopt: bool,
    pub workspace: Option<PathBuf>,
}

pub fn spawn(options: LiveOptions) -> EngineHandle {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (outbox, events) = mpsc::unbounded_channel();
    tokio::spawn(run(options, inbox, outbox));
    EngineHandle { commands, events }
}

#[derive(Default)]
struct SlotState {
    current: Option<(Reading, DateTime<Utc>)>,
    pending: Option<u64>,
}

struct Entry {
    meta: SessionMeta,
    slot: AccountSlot,
    native: Option<String>,
    source: Option<Source>,
}

enum Pending {
    Session {
        session: SessionId,
        started: DateTime<Utc>,
    },
    Login {
        slot: AccountSlot,
        swap: Option<Swap>,
    },
}

struct Swap {
    cli: PathBuf,
    backup: PathBuf,
    target: PathBuf,
}

enum Job {
    Reading(AccountSlot, u64, Result<Reading, Failure>),
    Login(AccountSlot, Result<(), &'static str>),
    History(SessionId, Result<Vec<AgentEvent>, String>),
    Rescan {
        found: Vec<Found>,
        after: Option<(SessionId, DateTime<Utc>)>,
    },
}

struct Live {
    profiles: Profiles,
    usage: HashMap<AccountSlot, SlotState>,
    sessions: HashMap<SessionId, Entry>,
    configs: HashMap<SessionId, SessionConfig>,
    projects: HashMap<ProjectId, Project>,
    owners: BTreeMap<String, String>,
    launches: HashMap<u64, Pending>,
    tasks: JoinSet<Job>,
    next_ticket: u64,
    signing_in: Option<AccountSlot>,
    events: mpsc::UnboundedSender<EngineEvent>,
}

fn capabilities(provider: ProviderId) -> Capabilities {
    let models = |names: &[&str]| {
        names
            .iter()
            .map(|name| ModelInfo {
                id: (*name).into(),
                label: (*name).into(),
            })
            .collect()
    };
    let modes = |names: &[&str]| {
        names
            .iter()
            .map(|name| ModeInfo {
                id: (*name).into(),
                label: (*name).into(),
            })
            .collect()
    };
    let slash = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(name, description)| SlashCommand {
                name: (*name).into(),
                description: (*description).into(),
            })
            .collect()
    };
    match provider {
        ProviderId::Claude => Capabilities {
            fork: true,
            revert: true,
            steer: true,
            compact: true,
            review: true,
            images: true,
            mentions: true,
            subagents: true,
            mcp_status: true,
            session_list: true,
            native_handoff: true,
            models: models(&["claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["ask", "accept-edits", "bypass"]),
            efforts: ["low", "medium", "high"].map(str::to_owned).to_vec(),
            slash_commands: slash(&[
                ("compact", "Summarize conversation to free context"),
                ("review", "Review current code changes"),
                ("context", "Inspect context window usage"),
                ("mcp", "Inspect MCP servers"),
            ]),
            ..Capabilities::default()
        },
        ProviderId::Codex => Capabilities {
            fork: true,
            revert: true,
            steer: true,
            compact: true,
            review: true,
            goals: true,
            images: true,
            mentions: true,
            subagents: true,
            mcp_status: true,
            in_app_login: true,
            session_list: true,
            native_handoff: true,
            models: models(&["gpt-5.4", "gpt-5.3-codex", "o4-mini"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["read-only", "auto", "full-access"]),
            efforts: ["low", "medium", "high", "xhigh"]
                .map(str::to_owned)
                .to_vec(),
            slash_commands: slash(&[
                ("compact", "Summarize conversation to free context"),
                ("review", "Review current code changes"),
                ("diff", "Show working tree changes"),
                ("status", "Show session and account status"),
            ]),
        },
        ProviderId::Devin => Capabilities {
            images: true,
            mentions: true,
            session_list: true,
            native_handoff: true,
            models: models(&["devin-adaptive", "devin-fast"]),
            modes: modes(&["build", "plan"]),
            permission_modes: modes(&["ask", "accept-edits"]),
            slash_commands: slash(&[("session-stats", "Show session statistics")]),
            ..Capabilities::default()
        },
    }
}

fn checking() -> UsageState {
    UsageState::Unavailable("Checking usage…".into())
}

fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    history::project_id(a) == history::project_id(b)
}

async fn run(
    options: LiveOptions,
    mut commands: mpsc::UnboundedReceiver<EngineCommand>,
    events: mpsc::UnboundedSender<EngineEvent>,
) {
    let profiles = Profiles::load(options.data.clone(), options.adopt);
    let owners = std::fs::read_to_string(options.data.join(OWNERS_FILE))
        .ok()
        .and_then(|text| toml::from_str(&text).ok())
        .unwrap_or_default();
    let mut live = Live {
        profiles,
        usage: HashMap::new(),
        sessions: HashMap::new(),
        configs: HashMap::new(),
        projects: HashMap::new(),
        owners,
        launches: HashMap::new(),
        tasks: JoinSet::new(),
        next_ticket: 0,
        signing_in: None,
        events,
    };
    if options.adopt {
        live.recover_devin_swap();
    }
    let stores = live.stores(None);
    let found = tokio::task::spawn_blocking(move || history::scan(&stores))
        .await
        .unwrap_or_default();
    let workspace = options
        .workspace
        .as_deref()
        .map(|dir| live.project_for(dir));
    for item in found {
        live.insert(item);
    }
    let mut sessions: Vec<SessionMeta> = live
        .sessions
        .values()
        .map(|entry| entry.meta.clone())
        .collect();
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    live.emit(EngineEvent::Snapshot(Snapshot {
        accounts: AccountSlot::ALL
            .map(|slot| live.profiles.account(slot, None))
            .to_vec(),
        projects: live.projects.values().cloned().collect(),
        sessions,
        usage: AccountSlot::USAGE
            .map(|slot| (slot.id(), checking()))
            .to_vec(),
        capabilities: AccountSlot::ALL
            .map(|slot| (slot.id(), capabilities(slot.provider())))
            .to_vec(),
        workspace,
    }));
    for slot in AccountSlot::USAGE {
        live.refresh(slot);
    }
    let mut interval = interval_at(Instant::now() + REFRESH_INTERVAL, REFRESH_INTERVAL);
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                Some(EngineCommand::Shutdown) | None => break,
                Some(command) => live.handle(command),
            },
            result = live.tasks.join_next(), if !live.tasks.is_empty() => {
                if let Some(Ok(job)) = result {
                    live.complete(job);
                }
            }
            _ = interval.tick() => {
                for slot in AccountSlot::USAGE {
                    live.refresh(slot);
                }
            }
        }
    }
}

impl Live {
    fn emit(&self, event: EngineEvent) {
        let _ = self.events.send(event);
    }

    fn notice(&self, level: NoticeLevel, text: impl Into<String>) {
        self.emit(EngineEvent::Notice(Notice {
            level,
            text: text.into(),
        }));
    }

    fn label(&self, slot: AccountSlot) -> String {
        self.profiles.account(slot, None).display_name()
    }

    fn stores(&self, slot: Option<AccountSlot>) -> Stores {
        let wanted = |candidate: AccountSlot| slot.is_none_or(|slot| slot == candidate);
        let mut codex: Vec<(AccountSlot, PathBuf)> = Vec::new();
        for candidate in [AccountSlot::CodexMain, AccountSlot::CodexAlt] {
            if let Some(home) = self.profiles.codex_store(candidate)
                && wanted(candidate)
                && !codex.iter().any(|(_, known)| same_dir(known, &home))
            {
                codex.push((candidate, home));
            }
        }
        let shared = if self.profiles.adopt {
            Stores::detect(Vec::new())
        } else {
            Stores::default()
        };
        Stores {
            codex,
            claude: shared.claude.filter(|_| wanted(AccountSlot::ClaudeMain)),
            devin: shared
                .devin
                .filter(|_| slot.is_none_or(|slot| slot.provider() == ProviderId::Devin)),
        }
    }

    fn project_for(&mut self, dir: &Path) -> ProjectId {
        let id = history::project_id(dir);
        self.projects.entry(id).or_insert_with(|| Project {
            id,
            root: dir.to_owned(),
            name: project_name(dir),
        });
        id
    }

    fn insert(&mut self, mut found: Found) -> (SessionMeta, bool, bool) {
        if let Some(slot) = self
            .owners
            .get(&found.native_id)
            .and_then(|slug| {
                AccountSlot::ALL
                    .into_iter()
                    .find(|slot| slot.slug() == slug)
            })
            .filter(|slot| slot.provider() == found.slot.provider())
        {
            found.slot = slot;
        }
        let id = found.session_id();
        let new_project = !self.projects.contains_key(&history::project_id(&found.cwd));
        let project = self.project_for(&found.cwd);
        let previous = self.sessions.get(&id).map(|entry| &entry.meta);
        let changed = previous
            .is_none_or(|meta| meta.updated_at != found.updated_at || meta.title != found.title);
        let meta = SessionMeta {
            id,
            account: found.slot.id(),
            project,
            title: previous
                .filter(|meta| meta.title != found.title && !changed)
                .map_or(found.title, |meta| meta.title.clone()),
            cwd: found.cwd,
            branch: None,
            updated_at: found.updated_at,
            archived: previous.is_some_and(|meta| meta.archived),
            worktree: previous.is_some_and(|meta| meta.worktree),
        };
        self.sessions.insert(
            id,
            Entry {
                meta: meta.clone(),
                slot: found.slot,
                native: Some(found.native_id),
                source: Some(found.source),
            },
        );
        (meta, new_project, changed)
    }

    fn upsert(&mut self, found: Found) {
        let (meta, new_project, changed) = self.insert(found);
        if new_project && let Some(project) = self.projects.get(&meta.project) {
            self.emit(EngineEvent::ProjectUpserted(project.clone()));
        }
        if changed {
            self.emit(EngineEvent::SessionUpserted(meta));
        }
    }

    fn update(&mut self, session: SessionId, change: impl FnOnce(&mut SessionMeta)) {
        if let Some(entry) = self.sessions.get_mut(&session) {
            change(&mut entry.meta);
            let meta = entry.meta.clone();
            self.emit(EngineEvent::SessionUpserted(meta));
        }
    }

    fn handle(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::AddProject { root } => {
                if root.is_dir() {
                    let id = self.project_for(&root);
                    if let Some(project) = self.projects.get(&id) {
                        self.emit(EngineEvent::ProjectUpserted(project.clone()));
                    }
                } else {
                    self.notice(
                        NoticeLevel::Warning,
                        format!("{} is not a folder", root.display()),
                    );
                }
            }
            EngineCommand::RemoveProject { project } => {
                let removed: Vec<SessionId> = self
                    .sessions
                    .values()
                    .filter(|entry| entry.meta.project == project)
                    .map(|entry| entry.meta.id)
                    .collect();
                for session in removed {
                    self.sessions.remove(&session);
                    self.emit(EngineEvent::SessionRemoved(session));
                }
                self.projects.remove(&project);
                self.emit(EngineEvent::ProjectRemoved(project));
            }
            EngineCommand::CreateSession { account, project } => {
                let (Some(slot), Some(root)) = (
                    AccountSlot::for_id(account),
                    self.projects
                        .get(&project)
                        .map(|project| project.root.clone()),
                ) else {
                    return self.notice(NoticeLevel::Warning, "That project or account is gone");
                };
                let meta = SessionMeta {
                    id: SessionId::random(),
                    account,
                    project,
                    title: DRAFT_TITLE.into(),
                    cwd: root,
                    branch: None,
                    updated_at: Utc::now(),
                    archived: false,
                    worktree: false,
                };
                self.sessions.insert(
                    meta.id,
                    Entry {
                        meta: meta.clone(),
                        slot,
                        native: None,
                        source: None,
                    },
                );
                self.emit(EngineEvent::SessionUpserted(meta));
            }
            EngineCommand::CreateWorktreeSession {
                account,
                project,
                branch,
            } => {
                let (Some(slot), Some(root)) = (
                    AccountSlot::for_id(account),
                    self.projects
                        .get(&project)
                        .map(|project| project.root.clone()),
                ) else {
                    return self.notice(NoticeLevel::Warning, "That project or account is gone");
                };
                let branch = branch
                    .filter(|b| !b.trim().is_empty())
                    .unwrap_or_else(|| format!("hl-{}", Utc::now().format("%m%d-%H%M%S")));
                let wt_dir = root.join(".worktrees").join(branch.replace('/', "-"));
                let created = std::process::Command::new("git")
                    .current_dir(&root)
                    .args(["worktree", "add", "-b", &branch])
                    .arg(&wt_dir)
                    .output();
                match created {
                    Ok(output) if output.status.success() => {
                        let meta = SessionMeta {
                            id: SessionId::random(),
                            account,
                            project,
                            title: format!("worktree:{branch}"),
                            cwd: wt_dir,
                            branch: Some(branch),
                            updated_at: Utc::now(),
                            archived: false,
                            worktree: true,
                        };
                        self.sessions.insert(
                            meta.id,
                            Entry {
                                meta: meta.clone(),
                                slot,
                                native: None,
                                source: None,
                            },
                        );
                        self.emit(EngineEvent::SessionUpserted(meta));
                    }
                    Ok(output) => {
                        let err = String::from_utf8_lossy(&output.stderr);
                        self.notice(
                            NoticeLevel::Warning,
                            format!("Could not create worktree: {}", err.trim()),
                        );
                    }
                    Err(err) => {
                        self.notice(
                            NoticeLevel::Warning,
                            format!("Could not run git worktree: {err}"),
                        );
                    }
                }
            }
            EngineCommand::ForkSession { session, .. } => {
                let Some(entry) = self.sessions.get(&session) else {
                    return;
                };
                let forked = SessionMeta {
                    id: SessionId::random(),
                    title: format!("{} (fork)", entry.meta.title),
                    updated_at: Utc::now(),
                    ..entry.meta.clone()
                };
                let slot = entry.slot;
                let source = entry.source.clone();
                let native = entry.native.clone();
                self.sessions.insert(
                    forked.id,
                    Entry {
                        meta: forked.clone(),
                        slot,
                        native,
                        source,
                    },
                );
                let id = forked.id;
                self.emit(EngineEvent::SessionUpserted(forked));
                self.load_history(id);
            }
            EngineCommand::RevertSession { session, turn, .. } => {
                self.emit(EngineEvent::SessionReverted { session, turn });
                self.notice(
                    NoticeLevel::Info,
                    format!("Rewound local view to turn {turn}. Open in CLI for provider rewind."),
                );
            }
            EngineCommand::ClearSession { session } => {
                if let Some(entry) = self.sessions.get_mut(&session) {
                    entry.native = None;
                    entry.source = None;
                    entry.meta.title = DRAFT_TITLE.into();
                    let meta = entry.meta.clone();
                    self.emit(EngineEvent::SessionUpserted(meta));
                }
                self.emit(EngineEvent::SessionCleared { session });
            }
            EngineCommand::CompactSession {
                session,
                instructions,
            } => {
                let prompt = match instructions.filter(|text| !text.trim().is_empty()) {
                    Some(text) => format!("/compact {text}"),
                    None => "/compact".into(),
                };
                self.launch(session, Some(prompt));
            }
            EngineCommand::SteerTurn { session, text, .. } => self.launch(session, Some(text)),
            EngineCommand::StartReview { session, target } => {
                let prompt = match target {
                    ReviewTarget::Uncommitted => "/review".into(),
                    ReviewTarget::BaseBranch(branch) => format!("/review {branch}"),
                    ReviewTarget::Commit(commit) => format!("/review {commit}"),
                    ReviewTarget::Custom(note) => format!("/review {note}"),
                };
                self.launch(session, Some(prompt));
            }
            EngineCommand::RenameSession { session, title } => {
                self.update(session, |meta| meta.title = title);
            }
            EngineCommand::ArchiveSession { session } => {
                self.update(session, |meta| meta.archived = true);
            }
            EngineCommand::DeleteSession { session } => {
                if let Some(entry) = self.sessions.remove(&session) {
                    self.configs.remove(&session);
                    self.emit(EngineEvent::SessionRemoved(session));
                    if entry.native.is_some() {
                        self.notice(
                            NoticeLevel::Info,
                            "Hidden from Hyperlattice. The CLI still keeps this session",
                        );
                    }
                }
            }
            EngineCommand::Prompt { session, text, .. } => self.launch(session, Some(text)),
            EngineCommand::OpenInCli { session } => self.launch(session, None),
            EngineCommand::LoadHistory { session } => self.load_history(session),
            EngineCommand::LaunchEnded { id, success } => self.launch_ended(id, success),
            EngineCommand::RefreshUsage { account } => {
                for slot in AccountSlot::USAGE
                    .into_iter()
                    .filter(|slot| account.is_none_or(|id| id == slot.id()))
                {
                    self.refresh(slot);
                }
            }
            EngineCommand::RefreshMcp { account } => {
                let cwd = self
                    .projects
                    .values()
                    .next()
                    .map(|project| project.root.clone());
                for slot in AccountSlot::ALL
                    .into_iter()
                    .filter(|slot| account.is_none_or(|id| id == slot.id()))
                {
                    let servers = read_mcp_servers(slot.provider(), cwd.as_deref());
                    self.emit(EngineEvent::McpStatus {
                        account: slot.id(),
                        servers,
                    });
                }
            }
            EngineCommand::ReconnectMcp { account, server } => {
                self.notice(
                    NoticeLevel::Info,
                    format!("Open the session in CLI to reconnect MCP server {server}."),
                );
                let _ = account;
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
            EngineCommand::SignIn {
                account,
                method,
                value,
            } => {
                if let Some(slot) = AccountSlot::for_id(account) {
                    self.sign_in(slot, method, value);
                }
            }
            EngineCommand::CancelTurn { .. }
            | EngineCommand::RespondPermission { .. }
            | EngineCommand::RespondQuestion { .. }
            | EngineCommand::RespondPlan { .. }
            | EngineCommand::StopSubagent { .. }
            | EngineCommand::Shutdown => {}
        }
    }

    fn load_history(&mut self, session: SessionId) {
        match self
            .sessions
            .get(&session)
            .and_then(|entry| entry.source.clone())
        {
            Some(source) => {
                self.tasks.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || history::load(&source))
                        .await
                        .unwrap_or_else(|_| Err("Could not read the session".into()));
                    Job::History(session, result)
                });
            }
            None if self.sessions.contains_key(&session) => self.emit(EngineEvent::History {
                session,
                events: Vec::new(),
            }),
            None => {}
        }
    }

    fn next_id(&mut self) -> u64 {
        self.next_ticket += 1;
        self.next_ticket
    }

    fn launch(&mut self, session: SessionId, prompt: Option<String>) {
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        let prompt = prompt.filter(|text| !text.trim().is_empty());
        let mut launch = native_session(
            &self.profiles,
            entry.slot,
            entry.native.as_deref(),
            prompt.as_deref(),
        );
        launch.cwd = Some(entry.meta.cwd.clone()).filter(|cwd| cwd.is_dir());
        launch.id = self.next_id();
        self.launches.insert(
            launch.id,
            Pending::Session {
                session,
                started: Utc::now(),
            },
        );
        self.emit(EngineEvent::SessionStatus {
            session,
            status: SessionStatus::Running,
        });
        self.emit(EngineEvent::Launch(launch));
    }

    fn launch_ended(&mut self, id: u64, success: bool) {
        match self.launches.remove(&id) {
            Some(Pending::Session { session, started }) => {
                self.emit(EngineEvent::SessionStatus {
                    session,
                    status: SessionStatus::Idle,
                });
                let Some(slot) = self.sessions.get(&session).map(|entry| entry.slot) else {
                    return;
                };
                if !success {
                    self.notice(
                        NoticeLevel::Warning,
                        format!("{} exited with an error", self.label(slot)),
                    );
                }
                self.rescan(slot, Some((session, started)));
                if AccountSlot::USAGE.contains(&slot) {
                    self.refresh(slot);
                }
            }
            Some(Pending::Login { slot, swap }) => {
                let moved = swap.map(|swap| finish_swap(&swap));
                match moved {
                    Some(Err(error)) => self.notice(
                        NoticeLevel::Warning,
                        format!("{}: {error}", self.label(slot)),
                    ),
                    Some(Ok(())) | None if success => self.notice(
                        NoticeLevel::Success,
                        format!("{} signed in. Checking usage", self.label(slot)),
                    ),
                    _ => self.notice(
                        NoticeLevel::Warning,
                        format!("{} sign-in did not finish", self.label(slot)),
                    ),
                }
                self.emit(EngineEvent::AccountUpserted(
                    self.profiles.account(slot, None),
                ));
                self.usage.entry(slot).or_default().current = None;
                self.refresh(slot);
                self.rescan(slot, None);
            }
            None => {}
        }
    }

    fn rescan(&mut self, slot: AccountSlot, after: Option<(SessionId, DateTime<Utc>)>) {
        let stores = self.stores(Some(slot));
        self.tasks.spawn(async move {
            let found = tokio::task::spawn_blocking(move || history::scan(&stores))
                .await
                .unwrap_or_default();
            Job::Rescan { found, after }
        });
    }

    fn resolve(&mut self, found: &mut Vec<Found>, session: SessionId, started: DateTime<Utc>) {
        let Some(entry) = self.sessions.get(&session) else {
            return;
        };
        if let Some(native) = entry.native.clone() {
            if let Some(index) = found.iter().position(|item| item.native_id == native) {
                let item = found.remove(index);
                self.upsert(item);
            }
            return self.load_history(session);
        }
        let (slot, cwd) = (entry.slot, entry.meta.cwd.clone());
        let candidate = found
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.slot.provider() == slot.provider()
                    && same_dir(&item.cwd, &cwd)
                    && item.updated_at >= started - ChronoDuration::seconds(10)
                    && !self
                        .sessions
                        .contains_key(&history::session_id(slot, &item.native_id))
            })
            .max_by_key(|(_, item)| item.updated_at)
            .map(|(index, _)| index);
        let Some(index) = candidate else {
            return;
        };
        let mut item = found.remove(index);
        if item.slot != slot {
            self.owners
                .insert(item.native_id.clone(), slot.slug().to_owned());
            if let Ok(text) = toml::to_string(&self.owners) {
                let _ = std::fs::write(self.profiles.data.join(OWNERS_FILE), text);
            }
            item.slot = slot;
        }
        let (meta, new_project, _) = self.insert(item);
        if new_project && let Some(project) = self.projects.get(&meta.project) {
            self.emit(EngineEvent::ProjectUpserted(project.clone()));
        }
        self.sessions.remove(&session);
        let id = meta.id;
        self.emit(EngineEvent::SessionReplaced {
            old: session,
            new: meta,
        });
        self.load_history(id);
    }

    fn sign_in(&mut self, slot: AccountSlot, method: LoginMethod, value: Option<String>) {
        let label = self.label(slot);
        match method {
            LoginMethod::Browser => {
                if self.signing_in.is_some() {
                    return self.notice(NoticeLevel::Info, "Finish the open browser sign-in first");
                }
                self.signing_in = Some(slot);
                self.usage.entry(slot).or_default().pending = None;
                let profiles = self.profiles.clone();
                let events = self.events.clone();
                let account = slot.id();
                let link: accounts::Link = Box::new(move |url| {
                    let _ = events.send(EngineEvent::LoginLink { account, url });
                });
                self.tasks.spawn(async move {
                    Job::Login(slot, accounts::sign_in(&profiles, slot, link).await)
                });
            }
            LoginMethod::Terminal => match native_login(&self.profiles, slot) {
                Ok((mut launch, swap)) => {
                    launch.id = self.next_id();
                    self.launches
                        .insert(launch.id, Pending::Login { slot, swap });
                    self.emit(EngineEvent::Launch(launch));
                }
                Err(error) => self.notice(NoticeLevel::Warning, format!("{label}: {error}")),
            },
            LoginMethod::Token => {
                let Some(token) = value.filter(|token| !token.trim().is_empty()) else {
                    return self.notice(NoticeLevel::Warning, "Paste a key or token first");
                };
                let profiles = self.profiles.clone();
                self.usage.entry(slot).or_default().pending = None;
                self.tasks.spawn(async move {
                    Job::Login(slot, accounts::save_token(&profiles, slot, &token).await)
                });
            }
            LoginMethod::Folder => {
                let text = value.unwrap_or_default();
                let text = text.trim().trim_matches('"');
                let path = match (text.strip_prefix('~'), dirs::home_dir()) {
                    (Some(rest), Some(home)) => home.join(rest.trim_start_matches(['/', '\\'])),
                    _ => PathBuf::from(text),
                };
                let checked = match slot.provider() {
                    ProviderId::Codex => accounts::check_codex_home(&path),
                    _ => Err("This account does not use a profile folder"),
                };
                match checked.map(|home| self.profiles.set_home(slot, home)) {
                    Ok(Ok(())) => {
                        self.notice(
                            NoticeLevel::Success,
                            format!("{label} now uses {}", path.display()),
                        );
                        self.emit(EngineEvent::AccountUpserted(
                            self.profiles.account(slot, None),
                        ));
                        self.usage.entry(slot).or_default().current = None;
                        self.refresh(slot);
                        self.rescan(slot, None);
                    }
                    Ok(Err(error)) => self.notice(
                        NoticeLevel::Error,
                        format!("Could not save the folder: {error}"),
                    ),
                    Err(error) => self.notice(NoticeLevel::Warning, format!("{label}: {error}")),
                }
            }
        }
    }

    fn recover_devin_swap(&self) {
        let Some(cli) = accounts::devin_cli_credentials() else {
            return;
        };
        let backup = cli.with_file_name(DEVIN_BACKUP);
        if !backup.exists() {
            return;
        }
        if cli.exists() {
            self.notice(
                NoticeLevel::Warning,
                format!(
                    "A Devin sign-in did not finish. Your earlier login is saved in {}",
                    backup.display()
                ),
            );
        } else if std::fs::rename(&backup, &cli).is_ok() {
            self.notice(
                NoticeLevel::Info,
                "Restored your Devin CLI login after an unfinished sign-in",
            );
        }
    }

    fn refresh(&mut self, slot: AccountSlot) {
        let state = self.usage.entry(slot).or_default();
        if state.pending.is_some() || self.signing_in == Some(slot) {
            return;
        }
        let profiles = self.profiles.clone();
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        state.pending = Some(ticket);
        self.tasks.spawn(async move {
            Job::Reading(slot, ticket, accounts::read(&profiles, slot).await)
        });
    }

    fn complete(&mut self, job: Job) {
        match job {
            Job::Login(slot, result) => {
                if self.signing_in == Some(slot) {
                    self.signing_in = None;
                }
                let label = self.label(slot);
                match result {
                    Ok(()) => {
                        self.usage.entry(slot).or_default().current = None;
                        self.emit(EngineEvent::AccountUpserted(
                            self.profiles.account(slot, None),
                        ));
                        self.emit(EngineEvent::Usage {
                            account: slot.id(),
                            state: checking(),
                        });
                        self.notice(NoticeLevel::Success, format!("{label} signed in"));
                    }
                    Err(error) => self.notice(NoticeLevel::Warning, format!("{label}: {error}")),
                }
                self.refresh(slot);
            }
            Job::History(session, result) => match result {
                Ok(events) => self.emit(EngineEvent::History { session, events }),
                Err(error) => self.notice(NoticeLevel::Warning, error),
            },
            Job::Rescan { mut found, after } => {
                if let Some((session, started)) = after {
                    self.resolve(&mut found, session, started);
                }
                for item in found {
                    self.upsert(item);
                }
            }
            Job::Reading(slot, ticket, result) => {
                let state = self.usage.entry(slot).or_default();
                if state.pending != Some(ticket) {
                    return;
                }
                state.pending = None;
                let usage = match result {
                    Ok(reading) => {
                        let usage = if reading.windows.is_empty() {
                            UsageState::Unavailable("Connected · no quota".into())
                        } else {
                            UsageState::Fresh(reading.windows.clone())
                        };
                        state.current = Some((reading, Utc::now()));
                        usage
                    }
                    Err(error) => {
                        if matches!(error, Failure::SignedOut) {
                            state.current = None;
                        }
                        match &state.current {
                            Some((reading, as_of)) if !reading.windows.is_empty() => {
                                UsageState::Stale {
                                    windows: reading.windows.clone(),
                                    as_of: *as_of,
                                }
                            }
                            _ => UsageState::Unavailable(error.message().into()),
                        }
                    }
                };
                let identity = state
                    .current
                    .as_ref()
                    .and_then(|(reading, _)| reading.identity.clone());
                self.emit(EngineEvent::AccountUpserted(
                    self.profiles.account(slot, identity),
                ));
                self.emit(EngineEvent::Usage {
                    account: slot.id(),
                    state: usage,
                });
            }
        }
    }
}

fn read_mcp_servers(provider: ProviderId, cwd: Option<&Path>) -> Vec<McpServerStatus> {
    let mut servers = Vec::new();
    let mut push_json_file = |path: &Path| {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            return;
        };
        let Some(map) = value.get("mcpServers").and_then(|v| v.as_object()) else {
            return;
        };
        for (name, config) in map {
            if servers.iter().any(|s: &McpServerStatus| s.name == *name) {
                continue;
            }
            let transport = config
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| {
                    if config.get("url").is_some() {
                        "http"
                    } else {
                        "stdio"
                    }
                })
                .to_owned();
            servers.push(McpServerStatus {
                name: name.clone(),
                transport,
                state: McpState::Connected,
                tools: Vec::new(),
            });
        }
    };
    if let Some(dir) = cwd {
        push_json_file(&dir.join(".mcp.json"));
    }
    if let Some(home) = dirs::home_dir() {
        match provider {
            ProviderId::Claude => {
                push_json_file(&home.join(".claude.json"));
                push_json_file(&home.join(".claude").join("settings.json"));
            }
            ProviderId::Codex => {
                if let Ok(text) = std::fs::read_to_string(home.join(".codex").join("config.toml"))
                    && let Ok(table) = text.parse::<toml::Table>()
                    && let Some(mcp) = table.get("mcp_servers").and_then(|v| v.as_table())
                {
                    for (name, entry) in mcp {
                        let transport = if entry.get("url").is_some() {
                            "http"
                        } else {
                            "stdio"
                        };
                        servers.push(McpServerStatus {
                            name: name.clone(),
                            transport: transport.into(),
                            state: McpState::Connected,
                            tools: Vec::new(),
                        });
                    }
                }
            }
            ProviderId::Devin => {}
        }
    }
    servers
}

fn codex_profile(
    profiles: &Profiles,
    slot: AccountSlot,
    env: &mut Vec<(String, String)>,
    args: &mut Vec<String>,
) {
    if !profiles.adopted(slot) {
        env.push((
            "CODEX_HOME".into(),
            profiles.directory(slot).to_string_lossy().into_owned(),
        ));
        args.extend(["-c".into(), "cli_auth_credentials_store=\"file\"".into()]);
    }
}

pub fn native_session(
    profiles: &Profiles,
    slot: AccountSlot,
    native: Option<&str>,
    prompt: Option<&str>,
) -> NativeLaunch {
    let mut env = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let program = match slot.provider() {
        ProviderId::Codex => {
            codex_profile(profiles, slot, &mut env, &mut args);
            if let Some(native) = native {
                args.extend(["resume".into(), native.into()]);
            }
            args.extend(prompt.map(str::to_owned));
            "codex"
        }
        ProviderId::Claude => {
            if let Some(native) = native {
                args.extend(["--resume".into(), native.into()]);
            }
            args.extend(prompt.map(str::to_owned));
            "claude"
        }
        ProviderId::Devin => {
            if let Some(key) = profiles.devin_key(slot) {
                env.push(("WINDSURF_API_KEY".into(), key));
                args.extend(["--process-model".into(), "in-process".into()]);
            }
            if let Some(native) = native {
                args.extend(["-r".into(), native.into()]);
            }
            if let Some(prompt) = prompt {
                args.extend(["--".into(), prompt.into()]);
            }
            "devin"
        }
    };
    NativeLaunch {
        id: 0,
        title: profiles.account(slot, None).display_name(),
        program: program.into(),
        args,
        env,
        cwd: None,
    }
}

fn native_login(
    profiles: &Profiles,
    slot: AccountSlot,
) -> Result<(NativeLaunch, Option<Swap>), String> {
    let mut env = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let mut swap = None;
    let program = match slot.provider() {
        ProviderId::Codex => {
            if !profiles.adopted(slot) {
                std::fs::create_dir_all(profiles.directory(slot))
                    .map_err(|error| format!("Could not create the profile: {error}"))?;
            }
            codex_profile(profiles, slot, &mut env, &mut args);
            args.extend(["login".into(), "--device-auth".into()]);
            "codex"
        }
        ProviderId::Devin => {
            if !profiles.adopted(slot) {
                let cli = accounts::devin_cli_credentials()
                    .ok_or("Could not find the Devin CLI profile")?;
                let backup = cli.with_file_name(DEVIN_BACKUP);
                if backup.exists() {
                    return Err(format!(
                        "An earlier sign-in did not finish. Check {}",
                        backup.display()
                    ));
                }
                let target = profiles.directory(slot);
                std::fs::create_dir_all(&target)
                    .map_err(|error| format!("Could not create the profile: {error}"))?;
                if cli.exists() {
                    std::fs::rename(&cli, &backup).map_err(|error| {
                        format!("Could not set your Devin login aside: {error}")
                    })?;
                }
                swap = Some(Swap {
                    cli,
                    backup,
                    target,
                });
            }
            args.extend([
                "auth".into(),
                "login".into(),
                "--process-model".into(),
                "in-process".into(),
            ]);
            "devin"
        }
        ProviderId::Claude => return Err("Sign in with Claude Code".into()),
    };
    Ok((
        NativeLaunch {
            id: 0,
            title: format!("Sign in to {}", profiles.account(slot, None).display_name()),
            program: program.into(),
            args,
            env,
            cwd: None,
        },
        swap,
    ))
}

fn finish_swap(swap: &Swap) -> Result<(), String> {
    let moved = if swap.cli.exists() {
        std::fs::copy(&swap.cli, swap.target.join("credentials.toml"))
            .and_then(|_| std::fs::remove_file(&swap.cli))
            .map_err(|error| format!("Could not save the new login: {error}"))
    } else {
        Err("The Devin CLI did not save a login".into())
    };
    if swap.backup.exists() {
        std::fs::rename(&swap.backup, &swap.cli).map_err(|error| {
            format!(
                "Could not restore your Devin login from {}: {error}",
                swap.backup.display()
            )
        })?;
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profiles() -> (tempfile::TempDir, Profiles) {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        (data, profiles)
    }

    #[test]
    fn resuming_uses_each_cli_and_the_account_profile() {
        let (_data, profiles) = profiles();
        let codex = native_session(&profiles, AccountSlot::CodexAlt, Some("abc"), Some("go on"));
        assert_eq!(codex.program, "codex");
        assert_eq!(codex.args[2..], ["resume", "abc", "go on"]);
        assert_eq!(codex.env[0].0, "CODEX_HOME");
        let claude = native_session(&profiles, AccountSlot::ClaudeMain, Some("5f0c"), None);
        assert_eq!(claude.args, ["--resume", "5f0c"]);
        assert!(claude.env.is_empty());
        let devin = native_session(&profiles, AccountSlot::DevinMain, None, Some("plan it"));
        assert_eq!(devin.args, ["--", "plan it"]);
    }

    #[test]
    fn a_finished_devin_swap_moves_the_new_login_and_restores_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("credentials.toml");
        let backup = dir.path().join(DEVIN_BACKUP);
        let target = dir.path().join("alt");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(&backup, "main").unwrap();
        std::fs::write(&cli, "alt").unwrap();
        finish_swap(&Swap {
            cli: cli.clone(),
            backup: backup.clone(),
            target: target.clone(),
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "main");
        assert_eq!(
            std::fs::read_to_string(target.join("credentials.toml")).unwrap(),
            "alt"
        );
        assert!(!backup.exists());
    }

    #[test]
    fn an_abandoned_devin_swap_still_restores_the_old_login() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("credentials.toml");
        let backup = dir.path().join(DEVIN_BACKUP);
        std::fs::write(&backup, "main").unwrap();
        let result = finish_swap(&Swap {
            cli: cli.clone(),
            backup,
            target: dir.path().to_owned(),
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&cli).unwrap(), "main");
    }

    #[tokio::test]
    async fn starts_with_every_account_and_the_launch_folder() {
        let data = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut engine = spawn(LiveOptions {
            data: data.path().to_owned(),
            adopt: false,
            workspace: Some(workspace.path().to_owned()),
        });
        let Some(EngineEvent::Snapshot(snapshot)) = engine.events.recv().await else {
            panic!("expected a snapshot first");
        };
        assert_eq!(snapshot.accounts.len(), AccountSlot::ALL.len());
        assert_eq!(snapshot.usage.len(), AccountSlot::USAGE.len());
        assert!(snapshot.sessions.is_empty());
        let project = snapshot.workspace.expect("the launch folder is a project");
        assert_eq!(snapshot.projects[0].root, workspace.path());
        engine
            .commands
            .send(EngineCommand::CreateSession {
                account: AccountSlot::CodexMain.id(),
                project,
            })
            .unwrap();
        let draft = loop {
            if let Some(EngineEvent::SessionUpserted(meta)) = engine.events.recv().await {
                break meta;
            }
        };
        engine
            .commands
            .send(EngineCommand::Prompt {
                session: draft.id,
                text: "fix the build".into(),
                attachments: Vec::new(),
            })
            .unwrap();
        let launch = loop {
            if let Some(EngineEvent::Launch(launch)) = engine.events.recv().await {
                break launch;
            }
        };
        assert_eq!(launch.program, "codex");
        assert_eq!(
            launch.args.last().map(String::as_str),
            Some("fix the build")
        );
        assert_eq!(launch.cwd.as_deref(), Some(workspace.path()));
    }
}

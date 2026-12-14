use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::terminal::ShellTask;
use crate::theme::Role;
use crate::ui;
use hl_core::{EngineCommand, McpState, Notice, NoticeLevel, SessionId, SessionStatus, ToolStatus};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    Context,
    Mcp,
    Tasks,
    Skills,
    Memory,
    Hooks,
    Plugins,
    Permissions,
    Doctor,
    Scripts,
}

impl Tab {
    pub const ALL: [Self; 10] = [
        Self::Context,
        Self::Mcp,
        Self::Tasks,
        Self::Skills,
        Self::Memory,
        Self::Hooks,
        Self::Plugins,
        Self::Permissions,
        Self::Doctor,
        Self::Scripts,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Mcp => "mcp",
            Self::Tasks => "tasks",
            Self::Skills => "skills",
            Self::Memory => "memory",
            Self::Hooks => "hooks",
            Self::Plugins => "plugins",
            Self::Permissions => "permissions",
            Self::Doctor => "doctor",
            Self::Scripts => "scripts",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Context => "Context & Cost",
            Self::Mcp => "MCP Servers",
            Self::Tasks => "Tasks & Agents",
            Self::Skills => "Skills",
            Self::Memory => "Memory & Rules",
            Self::Hooks => "Hooks",
            Self::Plugins => "Plugins",
            Self::Permissions => "Permissions",
            Self::Doctor => "Doctor",
            Self::Scripts => "Project Scripts",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryEntry {
    pub label: String,
    pub path: PathBuf,
    pub bytes: usize,
    pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookEntry {
    pub event: String,
    pub matcher: String,
    pub command: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginEntry {
    pub name: String,
    pub state: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorCheck {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScriptEntry {
    pub name: String,
    pub command: String,
    pub source: String,
    pub timeout_secs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub tab: Tab,
    pub cwd: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Skills(Vec<SkillEntry>),
    Memory(Vec<MemoryEntry>),
    Hooks(Vec<HookEntry>),
    Plugins(Vec<PluginEntry>),
    Permissions(Vec<String>),
    Doctor(Vec<DoctorCheck>),
    Scripts(Vec<ScriptEntry>),
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: Option<Tab>,
    cursor: usize,
    generation: u64,
    pending: bool,
    skills: Vec<SkillEntry>,
    memory: Vec<MemoryEntry>,
    hooks: Vec<HookEntry>,
    plugins: Vec<PluginEntry>,
    permission_rules: Vec<String>,
    doctor: Vec<DoctorCheck>,
    scripts: Vec<ScriptEntry>,
    shell_tasks: Vec<ShellTask>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Open(Tab),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Loaded(u64, Reply),
    SyncTasks(Vec<ShellTask>),
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("inspector.context", "Context & Cost: inspect token usage"),
        ("inspector.mcp", "MCP: inspect and reconnect MCP servers"),
        (
            "inspector.tasks",
            "Tasks & Agents: inspect subagents and background tasks",
        ),
        (
            "inspector.skills",
            "Skills: browse and run workspace skills",
        ),
        (
            "inspector.memory",
            "Memory: view and edit AGENTS.md / CLAUDE.md files",
        ),
        ("inspector.hooks", "Hooks: view configured agent hooks"),
        ("inspector.plugins", "Plugins: view installed plugins"),
        (
            "inspector.permissions",
            "Permissions: view session and project permission rules",
        ),
        ("inspector.doctor", "Doctor: run environment diagnostics"),
        ("inspector.scripts", "Scripts: run project commands"),
    ]
    .into_iter()
    .map(|(id, title)| CommandSpec::new(id, title))
    .collect()
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

fn open_tab(state: &mut State, tab: Tab, cx: &UpdateCx) -> Vec<Action> {
    state.open = Some(tab);
    state.cursor = 0;
    let cwd = cx
        .model
        .active_session()
        .map(|session| session.cwd.clone())
        .or_else(|| {
            cx.model
                .workspace
                .and_then(|id| cx.model.project(id))
                .map(|project| project.root.clone())
        });
    match tab {
        Tab::Mcp => {
            let account = cx.model.active_session().map(|session| session.account);
            vec![Action::Effect(Effect::Engine(EngineCommand::RefreshMcp {
                account,
            }))]
        }
        Tab::Context | Tab::Tasks => {
            state.pending = false;
            Vec::new()
        }
        Tab::Skills
        | Tab::Memory
        | Tab::Hooks
        | Tab::Plugins
        | Tab::Permissions
        | Tab::Doctor
        | Tab::Scripts => {
            state.generation += 1;
            state.pending = true;
            vec![Action::Effect(Effect::LoadInspector(Request {
                id: state.generation,
                tab,
                cwd,
            }))]
        }
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::SyncTasks(tasks) => {
            state.shell_tasks = tasks;
            if state.open == Some(Tab::Tasks) {
                state.cursor = state
                    .cursor
                    .min(row_count(state, Tab::Tasks, cx.model).saturating_sub(1));
            }
            Vec::new()
        }
        Msg::Open(tab) => open_tab(state, tab, cx),
        Msg::Command(command) => {
            let tab = match command.id.as_str() {
                "inspector.context" => Some(Tab::Context),
                "inspector.mcp" => Some(Tab::Mcp),
                "inspector.tasks" => Some(Tab::Tasks),
                "inspector.skills" => Some(Tab::Skills),
                "inspector.memory" => Some(Tab::Memory),
                "inspector.hooks" => Some(Tab::Hooks),
                "inspector.plugins" => Some(Tab::Plugins),
                "inspector.permissions" => Some(Tab::Permissions),
                "inspector.doctor" => Some(Tab::Doctor),
                "inspector.scripts" => Some(Tab::Scripts),
                _ => None,
            };
            match tab {
                Some(tab) => open_tab(state, tab, cx),
                None => Vec::new(),
            }
        }
        Msg::Loaded(id, reply) if id == state.generation => {
            state.pending = false;
            match reply {
                Reply::Skills(items) => state.skills = items,
                Reply::Memory(items) => state.memory = items,
                Reply::Hooks(items) => state.hooks = items,
                Reply::Plugins(items) => state.plugins = items,
                Reply::Permissions(items) => state.permission_rules = items,
                Reply::Doctor(items) => state.doctor = items,
                Reply::Scripts(items) => state.scripts = items,
            }
            Vec::new()
        }
        Msg::Loaded(..) => Vec::new(),
        Msg::Key(key) => {
            let Some(tab) = state.open else {
                return Vec::new();
            };
            let count = row_count(state, tab, cx.model);
            let limit = count.saturating_sub(1);
            match key.code {
                KeyCode::Esc => {
                    state.open = None;
                    Vec::new()
                }
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                    let index = Tab::ALL.iter().position(|&item| item == tab).unwrap_or(0);
                    let len = Tab::ALL.len();
                    let offset = if matches!(key.code, KeyCode::BackTab | KeyCode::Left) {
                        len - 1
                    } else {
                        1
                    };
                    open_tab(state, Tab::ALL[(index + offset) % len], cx)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    state.cursor = state.cursor.saturating_sub(1).min(limit);
                    Vec::new()
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    state.cursor = (state.cursor + 1).min(limit);
                    Vec::new()
                }
                KeyCode::Home => {
                    state.cursor = 0;
                    Vec::new()
                }
                KeyCode::End => {
                    state.cursor = limit;
                    Vec::new()
                }
                KeyCode::Char('r') => open_tab(state, tab, cx),
                KeyCode::Char('c') if tab == Tab::Context => {
                    state.open = None;
                    vec![Action::Command(Command::new("session.compact"))]
                }
                KeyCode::Char('m') if tab == Tab::Permissions => {
                    state.open = None;
                    vec![Action::Command(Command::new("composer.permission"))]
                }
                KeyCode::Char('e') => on_edit(state, tab),
                KeyCode::Char('x') if tab == Tab::Tasks => on_stop_task(state, cx),
                KeyCode::Enter => on_activate(state, tab, cx),
                _ => Vec::new(),
            }
        }
        Msg::Mouse(mouse) => {
            let Some(tab) = state.open else {
                return Vec::new();
            };
            let limit = row_count(state, tab, cx.model).saturating_sub(1);
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    state.cursor = state.cursor.saturating_sub(3).min(limit);
                }
                MouseEventKind::ScrollDown => {
                    state.cursor = (state.cursor + 3).min(limit);
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let inner = cx.layout.area.inner(Margin::new(1, 1));
                    let body = body_rect(inner);
                    if ui::contains(body, mouse.column, mouse.row) {
                        let first = first_visible(state.cursor.min(limit), body);
                        let index = first + usize::from(mouse.row - body.y);
                        if index <= limit {
                            state.cursor = index;
                        }
                    }
                }
                _ => {}
            }
            Vec::new()
        }
    }
}

fn on_edit(state: &mut State, tab: Tab) -> Vec<Action> {
    match tab {
        Tab::Memory => state
            .memory
            .get(state.cursor)
            .map(|entry| Action::Effect(Effect::OpenInEditor(entry.path.clone())))
            .into_iter()
            .collect(),
        Tab::Skills => state
            .skills
            .get(state.cursor)
            .and_then(|entry| entry.path.clone())
            .map(|path| Action::Effect(Effect::OpenInEditor(path)))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

fn task_sessions(model: &crate::model::Model) -> Vec<SessionId> {
    let running = |session: SessionId| {
        matches!(
            model.status_of(session),
            SessionStatus::Running | SessionStatus::WaitingPermission
        )
    };
    let mut sessions: Vec<SessionId> = model
        .sessions_in_sidebar_order()
        .into_iter()
        .filter(|session| running(*session))
        .collect();
    let archived: Vec<SessionId> = model
        .sessions()
        .filter(|meta| meta.archived && running(meta.id) && !sessions.contains(&meta.id))
        .map(|meta| meta.id)
        .collect();
    sessions.extend(archived);
    sessions
}

fn on_stop_task(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    let sessions = task_sessions(cx.model);
    if let Some(session) = sessions.get(state.cursor) {
        return vec![Action::Effect(Effect::Engine(EngineCommand::CancelTurn {
            session: *session,
        }))];
    }
    let subagents = cx
        .model
        .active_transcript()
        .map(|transcript| transcript.subagents())
        .unwrap_or_default();
    let subagent_index = state.cursor.saturating_sub(sessions.len());
    if let Some(agent) = subagents.get(subagent_index)
        && let Some(session) = cx.model.active
    {
        if matches!(agent.status, ToolStatus::Completed | ToolStatus::Failed) {
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: "Only running subagents can be stopped.".into(),
            })];
        }
        let can_stop = cx
            .model
            .active_session()
            .and_then(|meta| cx.model.capabilities.get(&meta.account))
            .is_some_and(|capabilities| capabilities.stop_subagents);
        if !can_stop {
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: "This provider cannot stop individual subagents; cancel the turn instead."
                    .into(),
            })];
        }
        return vec![Action::Effect(Effect::Engine(
            EngineCommand::StopSubagent {
                session,
                subagent: agent.id.clone(),
            },
        ))];
    }
    let Some(task) = state
        .shell_tasks
        .get(subagent_index.saturating_sub(subagents.len()))
    else {
        return Vec::new();
    };
    vec![Action::Command(Command::with_arg(
        "terminal.stopTask",
        task.id.to_string(),
    ))]
}

fn on_activate(state: &mut State, tab: Tab, cx: &UpdateCx) -> Vec<Action> {
    match tab {
        Tab::Mcp => {
            let Some(session) = cx.model.active_session() else {
                return Vec::new();
            };
            let Some(server) = cx
                .model
                .mcp
                .get(&session.account)
                .and_then(|list| list.get(state.cursor))
            else {
                return Vec::new();
            };
            vec![Action::Effect(Effect::Engine(
                EngineCommand::ReconnectMcp {
                    account: session.account,
                    server: server.name.clone(),
                },
            ))]
        }
        Tab::Tasks => {
            let Some(session) = task_sessions(cx.model).get(state.cursor).copied() else {
                return Vec::new();
            };
            state.open = None;
            vec![Action::SelectSession(session)]
        }
        Tab::Skills => {
            let Some(skill) = state.skills.get(state.cursor) else {
                return Vec::new();
            };
            let name = skill.name.clone();
            state.open = None;
            vec![Action::InsertComposerText(format!("/{name} "))]
        }
        Tab::Memory => on_edit(state, tab),
        Tab::Scripts => {
            let Some(script) = state.scripts.get(state.cursor) else {
                return Vec::new();
            };
            let cwd = cx.model.active_session().map(|session| session.cwd.clone());
            let command = script.command.clone();
            let name = script.name.clone();
            state.open = None;
            vec![
                Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: format!("Running script `{name}` in terminal…"),
                }),
                Action::Effect(Effect::RunInTerminal { cwd, command }),
            ]
        }
        Tab::Permissions => {
            state.open = None;
            vec![Action::Command(Command::new("composer.permission"))]
        }
        _ => Vec::new(),
    }
}

fn row_count(state: &State, tab: Tab, model: &crate::model::Model) -> usize {
    rows_for(state, tab, model).len()
}

fn body_rect(inner: Rect) -> Rect {
    let header = inner.height.min(2);
    Rect::new(
        inner.x,
        inner.y + header,
        inner.width,
        inner.height.saturating_sub(header + 1),
    )
}

fn first_visible(cursor: usize, area: Rect) -> usize {
    (cursor + 1).saturating_sub(usize::from(area.height))
}

fn format_tokens(count: u64) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}k", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn meter(pct: f32, width: usize) -> String {
    let clamped = pct.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * width as f32).round() as usize;
    let filled = filled.min(width);
    format!("{}{}", "█".repeat(filled), "░".repeat(width - filled))
}

fn rows_for(state: &State, tab: Tab, model: &crate::model::Model) -> Vec<(String, Role)> {
    match tab {
        Tab::Context => {
            let Some(session) = model.active_session() else {
                return vec![("No active session.".into(), Role::TextMuted)];
            };
            let usage = model
                .token_usage
                .get(&session.id)
                .cloned()
                .unwrap_or_default();
            let used = usage.context_used();
            let pct = usage.context_pct().unwrap_or(0.0);
            let mut out = vec![
                (
                    format!(
                        "Context window  {}  {:.0}% ({} / {})",
                        meter(pct, 20),
                        pct,
                        format_tokens(used),
                        if usage.context_window > 0 {
                            format_tokens(usage.context_window)
                        } else {
                            "—".into()
                        }
                    ),
                    if pct >= 85.0 {
                        Role::UsageHigh
                    } else if pct >= 60.0 {
                        Role::UsageMid
                    } else {
                        Role::UsageLow
                    },
                ),
                (String::new(), Role::Text),
                (
                    format!(
                        "  Input tokens      {:>10}",
                        format_tokens(usage.input_tokens)
                    ),
                    Role::Text,
                ),
                (
                    format!(
                        "  Output tokens     {:>10}",
                        format_tokens(usage.output_tokens)
                    ),
                    Role::Text,
                ),
            ];
            let reasoning_tokens = usage.reasoning_tokens.min(usage.output_tokens);
            if reasoning_tokens > 0 {
                out.extend([
                    (
                        format!(
                            "    Thinking        {:>10}",
                            format_tokens(reasoning_tokens)
                        ),
                        Role::TextMuted,
                    ),
                    (
                        format!(
                            "    Other output    {:>10}",
                            format_tokens(usage.other_output_tokens())
                        ),
                        Role::TextMuted,
                    ),
                ]);
            }
            out.extend([
                (
                    format!(
                        "  Cache read        {:>10}",
                        format_tokens(usage.cache_read_tokens)
                    ),
                    Role::TextMuted,
                ),
                (
                    format!(
                        "  Cache write       {:>10}",
                        format_tokens(usage.cache_write_tokens)
                    ),
                    Role::TextMuted,
                ),
                (
                    format!(
                        "  Estimated cost    {:>10}",
                        usage
                            .cost_usd
                            .map_or_else(|| "—".into(), |cost| format!("${cost:.2}"))
                    ),
                    Role::Accent,
                ),
                (String::new(), Role::Text),
            ]);
            if let Some(config) = model.configs.get(&session.id) {
                let model_name = config.model.as_deref().unwrap_or("default");
                let effort = config.effort.as_deref().unwrap_or("default");
                let fast = if config.fast { " · fast" } else { "" };
                out.push((
                    format!("  Active model      {model_name} · effort {effort}{fast}"),
                    Role::TextMuted,
                ));
            }
            if let Some(transcript) = model.active_transcript() {
                out.push((
                    format!(
                        "  Checkpoints       {} user turns · {} items · {} diffs",
                        transcript.checkpoints().len(),
                        transcript.items.len(),
                        transcript.diffs().len()
                    ),
                    Role::TextMuted,
                ));
            }
            out.push((
                format!("  Session           {} ({})", session.title, session.id),
                Role::TextMuted,
            ));
            let project_root = model
                .project(session.project)
                .map(|project| project.root.clone());
            let split_environment = project_root
                .as_ref()
                .is_some_and(|root| session.worktree || root != &session.cwd);
            if let Some(root) =
                project_root.filter(|root| split_environment && root != &session.cwd)
            {
                out.push((
                    format!("  Project root      {}", crate::paths::display(&root)),
                    Role::TextMuted,
                ));
            }
            let directory_label = if session.worktree {
                "Worktree"
            } else if split_environment {
                "Working directory"
            } else {
                "Directory"
            };
            out.push((
                format!(
                    "  {:<17} {}{}",
                    directory_label,
                    crate::paths::display(&session.cwd),
                    session
                        .branch
                        .as_deref()
                        .map(|b| format!("  ·  branch {b}"))
                        .unwrap_or_default()
                ),
                Role::TextMuted,
            ));
            if let Some(goal) = model.goals.get(&session.id) {
                let state_tag = if goal.paused { " (paused)" } else { "" };
                out.push((
                    format!("  Goal{state_tag}             {}", goal.objective),
                    Role::Accent,
                ));
            }
            let tags = model.session_tags(session.id);
            if !tags.is_empty() {
                out.push((
                    format!("  Tags              {}", crate::model::format_tags(tags)),
                    Role::Accent,
                ));
            }
            if let Some(note) = model.session_note(session.id) {
                out.push((format!("  Note              {note}"), Role::TextMuted));
            }
            out
        }
        Tab::Mcp => {
            let Some(session) = model.active_session() else {
                return vec![("No active session.".into(), Role::TextMuted)];
            };
            let servers = model
                .mcp
                .get(&session.account)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if servers.is_empty() {
                return vec![(
                    "No MCP servers configured for this account (.mcp.json / CLI config).".into(),
                    Role::TextMuted,
                )];
            }
            servers
                .iter()
                .map(|server| {
                    let (icon, status, role) = match &server.state {
                        McpState::Connected => ("●", "connected".to_owned(), Role::Success),
                        McpState::Unverified => ("?", "unverified".to_owned(), Role::TextMuted),
                        McpState::Disconnected => ("○", "disconnected".to_owned(), Role::TextMuted),
                        McpState::NeedsAuth => ("!", "needs sign-in".to_owned(), Role::Warning),
                        McpState::Error(err) => ("✕", err.clone(), Role::Error),
                    };
                    let tools = if server.tools.is_empty() {
                        String::new()
                    } else {
                        format!("  ·  {} tools", server.tools.len())
                    };
                    (
                        format!(
                            "{icon} {:<18} {:<7} {status}{tools}",
                            server.name, server.transport
                        ),
                        role,
                    )
                })
                .collect()
        }
        Tab::Tasks => {
            let sessions = task_sessions(model);
            let mut rows: Vec<(String, Role)> = sessions
                .iter()
                .filter_map(|session| {
                    let meta = model.session(*session)?;
                    let (icon, label, role) = match model.status_of(*session) {
                        SessionStatus::WaitingPermission => {
                            ("?", "waiting for permission", Role::Warning)
                        }
                        SessionStatus::Running => ("◐", "running", Role::StatusRunning),
                        _ => return None,
                    };
                    Some((format!("{icon} [chat] {}  ·  {label}", meta.title), role))
                })
                .collect();
            let subagents = model
                .active_transcript()
                .map(|transcript| transcript.subagents())
                .unwrap_or_default();
            rows.extend(subagents.into_iter().map(|agent| {
                let (icon, role) = match agent.status {
                    ToolStatus::InProgress | ToolStatus::Pending => ("◐", Role::StatusRunning),
                    ToolStatus::Completed => ("✓", Role::Success),
                    ToolStatus::Failed => ("✕", Role::Error),
                };
                (
                    format!(
                        "{icon} [{}] {}  ·  {}",
                        agent.kind, agent.title, agent.summary
                    ),
                    role,
                )
            }));
            rows.extend(state.shell_tasks.iter().map(|task| {
                if task.ended {
                    (
                        format!("✓ [shell] {}  ·  exited", task.label),
                        Role::Success,
                    )
                } else {
                    (
                        format!("◐ [shell] {}  ·  running", task.label),
                        Role::StatusRunning,
                    )
                }
            }));
            if rows.is_empty() {
                return vec![(
                    "No running chats, subagents, or background tasks.".into(),
                    Role::TextMuted,
                )];
            }
            rows
        }
        Tab::Skills => {
            if state.pending {
                return vec![("Scanning workspace skills…".into(), Role::TextMuted)];
            }
            if state.skills.is_empty() {
                return vec![(
                    "No skills found in .devin/skills, .claude/skills, .agents/skills, or home."
                        .into(),
                    Role::TextMuted,
                )];
            }
            state
                .skills
                .iter()
                .map(|skill| {
                    (
                        format!("/{:<22} {}", skill.name, skill.description),
                        Role::Text,
                    )
                })
                .collect()
        }
        Tab::Memory => {
            if state.pending {
                return vec![(
                    "Scanning AGENTS.md / CLAUDE.md files…".into(),
                    Role::TextMuted,
                )];
            }
            if state.memory.is_empty() {
                return vec![(
                    "No AGENTS.md or CLAUDE.md files found. Run /init to create one.".into(),
                    Role::TextMuted,
                )];
            }
            state
                .memory
                .iter()
                .map(|entry| {
                    (
                        format!(
                            "{:<24} {:>6} B  ·  {}",
                            entry.label, entry.bytes, entry.preview
                        ),
                        Role::Text,
                    )
                })
                .collect()
        }
        Tab::Hooks => {
            if state.pending {
                return vec![("Loading hooks configuration…".into(), Role::TextMuted)];
            }
            if state.hooks.is_empty() {
                return vec![(
                    "No hooks configured in .claude/settings.json or user settings.".into(),
                    Role::TextMuted,
                )];
            }
            state
                .hooks
                .iter()
                .map(|hook| {
                    (
                        format!(
                            "{:<16} {:<14} {}  ({})",
                            hook.event, hook.matcher, hook.command, hook.source
                        ),
                        Role::Text,
                    )
                })
                .collect()
        }
        Tab::Plugins => {
            if state.pending {
                return vec![("Scanning installed plugins…".into(), Role::TextMuted)];
            }
            if state.plugins.is_empty() {
                return vec![(
                    "No plugins detected in ~/.claude/plugins or workspace.".into(),
                    Role::TextMuted,
                )];
            }
            state
                .plugins
                .iter()
                .map(|plugin| {
                    (
                        format!("{:<24} {:<12} {}", plugin.name, plugin.state, plugin.source),
                        Role::Text,
                    )
                })
                .collect()
        }
        Tab::Permissions => {
            let mut rows = Vec::new();
            if let Some(session) = model.active_session() {
                let mode = model
                    .configs
                    .get(&session.id)
                    .and_then(|cfg| cfg.permission.as_deref())
                    .unwrap_or("default");
                rows.push((format!("Active permission mode: {mode}"), Role::Accent));
            }
            if state.pending {
                rows.push(("Loading permission rules…".into(), Role::TextMuted));
            } else if state.permission_rules.is_empty() {
                rows.push((
                    "No explicit allow/deny rules found in settings.json.".into(),
                    Role::TextMuted,
                ));
            } else {
                for rule in &state.permission_rules {
                    rows.push((format!("  {rule}"), Role::Text));
                }
            }
            rows
        }
        Tab::Doctor => {
            if state.pending {
                return vec![("Running environment diagnostics…".into(), Role::TextMuted)];
            }
            state
                .doctor
                .iter()
                .map(|check| {
                    let (icon, role) = if check.ok {
                        ("✓", Role::Success)
                    } else {
                        ("!", Role::Warning)
                    };
                    (format!("{icon} {:<18} {}", check.name, check.detail), role)
                })
                .collect()
        }
        Tab::Scripts => {
            if state.pending {
                return vec![("Discovering project scripts…".into(), Role::TextMuted)];
            }
            if state.scripts.is_empty() {
                return vec![(
                    "No scripts found in package.json, Cargo.toml, Makefile, or .hyperlattice.toml."
                        .into(),
                    Role::TextMuted,
                )];
            }
            state
                .scripts
                .iter()
                .map(|script| {
                    (
                        format!(
                            "{:<18} {:<36} ({})",
                            script.name, script.command, script.source
                        ),
                        Role::Text,
                    )
                })
                .collect()
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(tab) = state.open else {
        return;
    };
    let Some(inner) = ui::panel(area, buf, tab.title(), cx.theme) else {
        return;
    };
    let width = usize::from(inner.width);
    let mut x = inner.x;
    for candidate in Tab::ALL {
        let label = format!(" {} ", candidate.id());
        let label_width = u16::try_from(label.len()).unwrap_or(u16::MAX);
        if x.saturating_add(label_width) > inner.right() {
            break;
        }
        let style = if candidate == tab {
            cx.theme
                .pair(Role::TextInverse, Role::Accent)
                .add_modifier(Modifier::BOLD)
        } else {
            cx.theme.fg(Role::TextMuted)
        };
        buf.set_stringn(x, inner.y, label, usize::from(label_width), style);
        x += label_width + 1;
    }
    let body = body_rect(inner);
    let rows = rows_for(state, tab, cx.model);
    let cursor = state.cursor.min(rows.len().saturating_sub(1));
    let first = first_visible(cursor, body);
    for (y, (index, (line, role))) in
        (body.y..body.bottom()).zip(rows.into_iter().enumerate().skip(first))
    {
        let style = if index == cursor {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(role)
        };
        buf.set_style(Rect::new(body.x, y, body.width, 1), style);
        buf.set_stringn(body.x, y, line, usize::from(body.width), style);
    }
    if inner.height > 1 {
        let hint = match tab {
            Tab::Context => "c compact context  ·  Tab next view  ·  Esc close",
            Tab::Mcp => "Enter reconnect  ·  r refresh  ·  Tab next view  ·  Esc close",
            Tab::Tasks => "Enter focus chat  ·  x stop task  ·  Tab next view  ·  Esc close",
            Tab::Skills => "Enter insert skill  ·  e open SKILL.md  ·  Tab next view  ·  Esc close",
            Tab::Memory => "Enter/e open in editor  ·  r refresh  ·  Tab next view  ·  Esc close",
            Tab::Permissions => "m change mode  ·  r refresh  ·  Tab next view  ·  Esc close",
            Tab::Scripts => "Enter run in terminal  ·  r refresh  ·  Tab next view  ·  Esc close",
            _ => "r refresh  ·  Tab next view  ·  Esc close",
        };
        buf.set_stringn(
            inner.x,
            inner.bottom() - 1,
            hint,
            width,
            cx.theme.fg(Role::TextFaint),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Msg, Reply, ScriptEntry, SkillEntry};
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render, type_text};
    use hl_core::{AgentEvent, EngineCommand, EngineEvent, SubagentInfo, ToolStatus};

    #[test]
    fn context_and_mcp_and_tasks_inspectors_render_and_dispatch_actions() {
        let mut state = booted(120, 32);
        press(&mut state, "alt+3");
        let session = state.model.active.unwrap();
        let account = state.model.active_session().unwrap().account;

        press(&mut state, "alt+i");
        let screen = render(&state);
        assert!(screen.contains("Context & Cost") && screen.contains("33%"));
        assert!(screen.contains("$0.18"));
        assert!(screen.contains("Directory"));
        assert!(!screen.contains("Project root"));
        assert!(!screen.contains("Thinking"));
        assert!(!screen.contains("Other output"));
        let project = state.model.active_session().unwrap().project;
        let root = state.model.project(project).unwrap().root.clone();
        let worktree = root.join("linked-worktree");
        state
            .model
            .sessions_mut()
            .find(|meta| meta.id == session)
            .unwrap()
            .cwd = worktree.clone();
        state
            .model
            .sessions_mut()
            .find(|meta| meta.id == session)
            .unwrap()
            .worktree = true;
        let screen = render(&state);
        assert!(screen.contains("Project root"));
        assert!(screen.contains("Worktree"));
        assert!(screen.contains("linked-worktree"));
        state
            .model
            .token_usage
            .get_mut(&session)
            .unwrap()
            .reasoning_tokens = 700;
        let screen = render(&state);
        assert!(screen.contains("Thinking"));
        assert!(screen.contains("Other output"));
        let output_tokens = state.model.token_usage.get(&session).unwrap().output_tokens;
        state
            .model
            .token_usage
            .get_mut(&session)
            .unwrap()
            .reasoning_tokens = output_tokens + 500;
        let screen = render(&state);
        assert!(screen.lines().any(|line| {
            line.contains("Thinking") && line.contains(&super::format_tokens(output_tokens))
        }));
        assert!(screen.lines().any(|line| {
            line.contains("Other output") && line.contains(&super::format_tokens(0))
        }));
        state
            .model
            .token_usage
            .get_mut(&session)
            .unwrap()
            .reasoning_tokens = 0;
        let screen = render(&state);
        assert!(!screen.contains("Thinking"));
        assert!(!screen.contains("Other output"));
        state
            .model
            .sessions_mut()
            .find(|meta| meta.id == session)
            .unwrap()
            .cwd = root.clone();
        let screen = render(&state);
        assert!(!screen.contains("Project root"));
        assert!(screen.contains("Worktree"));
        state
            .model
            .sessions_mut()
            .find(|meta| meta.id == session)
            .unwrap()
            .cwd = worktree.clone();
        assert_eq!(
            press(&mut state, "c"),
            vec![Effect::Engine(EngineCommand::CompactSession {
                session,
                instructions: None,
            })]
        );

        update(&mut state, Action::Focus(crate::app::Focus::Composer));
        type_text(&mut state, "/mcp");
        let effects = press(&mut state, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::RefreshMcp {
                account: Some(account),
            })]
        );
        let screen = render(&state);
        assert!(screen.contains("github") && screen.contains("postgres"));
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::ReconnectMcp {
                account,
                server: "postgres".into(),
            })]
        );
        press(&mut state, "esc");

        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::SubagentUpdate(SubagentInfo {
                    id: "sub-1".into(),
                    title: "Inspect auth".into(),
                    kind: "explore".into(),
                    status: ToolStatus::InProgress,
                    summary: "Reading files".into(),
                }),
            }),
        );
        update(&mut state, Action::Focus(crate::app::Focus::Composer));
        type_text(&mut state, "/tasks");
        press(&mut state, "enter");
        assert!(render(&state).contains("Inspect auth"));
        press(&mut state, "down");
        state
            .model
            .capabilities
            .get_mut(&account)
            .unwrap()
            .stop_subagents = false;
        assert!(press(&mut state, "x").is_empty());
        assert!(render(&state).contains("cannot stop individual subagents"));
        state
            .model
            .capabilities
            .get_mut(&account)
            .unwrap()
            .stop_subagents = true;
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::SubagentUpdate(SubagentInfo {
                    id: "sub-1".into(),
                    title: "Inspect auth".into(),
                    kind: "explore".into(),
                    status: ToolStatus::Completed,
                    summary: "Done".into(),
                }),
            }),
        );
        assert!(press(&mut state, "x").is_empty());
        assert!(render(&state).contains("Only running subagents can be stopped"));
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::SubagentUpdate(SubagentInfo {
                    id: "sub-1".into(),
                    title: "Inspect auth".into(),
                    kind: "explore".into(),
                    status: ToolStatus::InProgress,
                    summary: "Reading files".into(),
                }),
            }),
        );
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Engine(EngineCommand::StopSubagent {
                session,
                subagent: "sub-1".into(),
            })]
        );
    }

    #[test]
    fn tasks_lists_and_stops_background_shells() {
        let mut state = booted(120, 32);
        for _ in 0..2 {
            update(
                &mut state,
                Action::Command(crate::commands::Command::new("terminal.newShell")),
            );
        }
        update(&mut state, Action::Focus(crate::app::Focus::Composer));

        type_text(&mut state, "/tasks");
        press(&mut state, "enter");
        let screen = render(&state);
        assert!(screen.contains("[shell] Shell 1") && screen.contains("running"));

        press(&mut state, "down");
        let effects = press(&mut state, "x");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Terminal(crate::terminal::Operation::Close(_))
        )));
        let effects = press(&mut state, "x");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Terminal(crate::terminal::Operation::Close(_))
        )));
        assert!(!render(&state).contains("[shell] Shell 1"));
    }

    #[test]
    fn tasks_focuses_and_cancels_running_chats() {
        let mut state = booted(120, 32);
        let active = state.model.active.unwrap();
        let target = state
            .model
            .sessions()
            .find(|session| session.id != active)
            .unwrap()
            .id;
        let title = state.model.session(target).unwrap().title.clone();
        state
            .model
            .status
            .insert(target, hl_core::SessionStatus::Running);
        state
            .model
            .sessions_mut()
            .find(|session| session.id == target)
            .unwrap()
            .archived = true;

        type_text(&mut state, "/tasks");
        press(&mut state, "enter");
        assert!(render(&state).contains(&format!("[chat] {title}")));
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Engine(EngineCommand::CancelTurn {
                session: target
            })]
        );
        press(&mut state, "enter");
        assert_eq!(state.model.active, Some(target));
    }

    #[test]
    fn skills_insert_into_composer_and_scripts_run_in_terminal() {
        let mut state = booted(120, 32);
        type_text(&mut state, "/skills");
        let effects = press(&mut state, "enter");
        let [Effect::LoadInspector(request)] = &effects[..] else {
            panic!("expected LoadInspector, got {effects:?}");
        };
        update(
            &mut state,
            Action::Inspector(Msg::Loaded(
                request.id,
                Reply::Skills(vec![SkillEntry {
                    name: "rust-patterns".into(),
                    description: "Idiomatic Rust".into(),
                    path: None,
                }]),
            )),
        );
        assert!(render(&state).contains("/rust-patterns"));
        press(&mut state, "enter");
        assert!(render(&state).contains("/rust-patterns "));

        press(&mut state, "ctrl+c");
        type_text(&mut state, "/scripts");
        let effects = press(&mut state, "enter");
        let [Effect::LoadInspector(request)] = &effects[..] else {
            panic!("expected LoadInspector, got {effects:?}");
        };
        update(
            &mut state,
            Action::Inspector(Msg::Loaded(
                request.id,
                Reply::Scripts(vec![ScriptEntry {
                    name: "test".into(),
                    command: "cargo test".into(),
                    source: "Cargo.toml".into(),
                    timeout_secs: None,
                }]),
            )),
        );
        assert!(render(&state).contains("cargo test"));
        let effects = press(&mut state, "enter");
        assert!(effects.iter().any(|e| matches!(e, Effect::Terminal(_))));
    }
}

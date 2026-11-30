use crate::clipboard::Clip;
use crate::commands::{Command, CommandSpec, Registry};
use crate::keymap::{Keymap, WhenContext};
use crate::layout::{self, Layout, LayoutInput};
use crate::model::Model;
use crate::picker::{self, Purpose, SettingKind};
use crate::prefs::Prefs;
use crate::theme::{Role, Theme};
use crate::{composer, header, notices, palette, settings, sidebar, terminal, transcript, ui};
use chrono::{DateTime, Utc};
use hl_core::{
    AgentEvent, Attachment, EngineCommand, EngineEvent, Notice, NoticeLevel, PermissionKind,
    ProjectId, SessionId, SessionSetting, SessionStatus, StopReason,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyEvent, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use std::collections::VecDeque;
use std::path::PathBuf;

pub type ActionSender = tokio::sync::mpsc::UnboundedSender<Action>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Focus {
    Sidebar,
    Transcript,
    Composer,
    Terminal,
}

#[derive(Debug)]
pub enum Action {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Resize(u16, u16),
    Tick(DateTime<Utc>),
    Engine(EngineEvent),
    Command(Command),
    Sidebar(sidebar::Msg),
    Header(header::Msg),
    Transcript(transcript::Msg),
    Composer(composer::Msg),
    Palette(palette::Msg),
    Picker(picker::Msg),
    Terminal(terminal::Msg),
    Settings(settings::Msg),
    Notices(notices::Msg),
    Focus(Focus),
    SelectSession(SessionId),
    SubmitPrompt {
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
    },
    OpenPicker(picker::Spec),
    Picked {
        purpose: Purpose,
        value: String,
    },
    Notify(Notice),
    Clipboard(Clip),
    ThemeLoaded {
        name: String,
        theme: Theme,
    },
    Effect(Effect),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Engine(EngineCommand),
    Quit,
    CopyText(String),
    ReadClipboard,
    SavePrefs,
    OpenInEditor(PathBuf),
    LoadTheme(String),
    ReadProviderVersions,
    Terminal(terminal::Operation),
    ListProjectFiles { session: SessionId, cwd: PathBuf },
}

pub struct UpdateCx<'a> {
    pub model: &'a Model,
    pub layout: &'a Layout,
    pub commands: &'a Registry,
    pub keymap: &'a Keymap,
    pub theme: &'a Theme,
    pub themes: &'a [String],
    pub focus: Focus,
}

pub struct ViewCx<'a> {
    pub model: &'a Model,
    pub theme: &'a Theme,
    pub themes: &'a [String],
    pub layout: &'a Layout,
    pub commands: &'a Registry,
    pub keymap: &'a Keymap,
    pub focus: Focus,
}

pub struct AppOptions {
    pub theme: Theme,
    pub themes: Vec<String>,
    pub keymap: Keymap,
    pub prefs: Prefs,
    pub size: (u16, u16),
    pub now: DateTime<Utc>,
    pub actions: ActionSender,
}

pub struct AppState {
    pub model: Model,
    pub theme: Theme,
    pub themes: Vec<String>,
    pub keymap: Keymap,
    pub commands: Registry,
    pub layout: Layout,
    pub size: (u16, u16),
    pub focus: Focus,
    pub sidebar: sidebar::State,
    pub transcript: transcript::State,
    pub composer: composer::State,
    pub palette: palette::State,
    pub picker: picker::State,
    pub terminal: terminal::State,
    pub settings: settings::State,
    pub notices: notices::State,
    theme_pref: Option<String>,
    restore_session: Option<SessionId>,
    select_created_session: bool,
    focus_after_permission: Option<Focus>,
}

macro_rules! cx {
    ($state:expr) => {
        UpdateCx {
            model: &$state.model,
            layout: &$state.layout,
            commands: &$state.commands,
            keymap: &$state.keymap,
            theme: &$state.theme,
            themes: &$state.themes,
            focus: $state.focus,
        }
    };
}

impl AppState {
    pub fn new(options: AppOptions) -> Self {
        let mut sidebar = sidebar::State::default();
        sidebar::apply_prefs(&mut sidebar, &options.prefs);
        let mut settings = settings::State::default();
        settings::apply_prefs(&mut settings, &options.prefs);
        let mut state = Self {
            model: Model::new(options.now),
            theme: options.theme,
            themes: options.themes,
            keymap: options.keymap,
            commands: Registry::builtin(),
            layout: Layout::default(),
            size: options.size,
            focus: Focus::Composer,
            sidebar,
            transcript: transcript::State::default(),
            composer: composer::State::default(),
            palette: palette::State::default(),
            picker: picker::State::default(),
            terminal: terminal::State::new(options.actions),
            settings,
            notices: notices::State::default(),
            theme_pref: options.prefs.theme,
            restore_session: options.prefs.last_session,
            select_created_session: false,
            focus_after_permission: None,
        };
        state.relayout();
        state
    }

    pub fn prefs(&self) -> Prefs {
        let mut prefs = Prefs {
            last_session: self.model.active,
            theme: self.theme_pref.clone(),
            ..Prefs::default()
        };
        sidebar::write_prefs(&self.sidebar, &mut prefs);
        settings::write_prefs(&self.settings, &mut prefs);
        prefs
    }

    pub fn when_context(&self) -> WhenContext {
        let mut context = WhenContext::default();
        context.set("terminalFocus", self.focus == Focus::Terminal);
        context.set("terminalOpen", terminal::is_open(&self.terminal));
        context.set("composerFocus", self.focus == Focus::Composer);
        context.set("sidebarFocus", self.focus == Focus::Sidebar);
        context.set("transcriptFocus", self.focus == Focus::Transcript);
        context.set("composerEmpty", composer::is_empty(&self.composer));
        context.set(
            "turnRunning",
            self.model
                .active
                .is_some_and(|session| self.model.turn_running(session)),
        );
        context.set("permissionPending", self.permission_pending());
        context
    }

    fn permission_pending(&self) -> bool {
        self.model
            .active_transcript()
            .is_some_and(|transcript| transcript.pending_permission().is_some())
    }

    fn relayout(&mut self) {
        self.layout = layout::compute(&LayoutInput {
            width: self.size.0,
            height: self.size.1,
            sidebar_open: sidebar::is_open(&self.sidebar),
            terminal_open: terminal::is_open(&self.terminal),
            terminal_height: terminal::preferred_height(&self.terminal),
            composer_lines: composer::height(&self.composer),
        });
        if !self.focus_is_visible(self.focus) {
            self.focus = Focus::Composer;
        }
    }

    fn focus_is_visible(&self, focus: Focus) -> bool {
        match focus {
            Focus::Sidebar => self.layout.sidebar.is_some(),
            Focus::Terminal => self.layout.terminal.is_some_and(|area| !area.is_empty()),
            Focus::Transcript | Focus::Composer => true,
        }
    }

    fn focus_ring(&self) -> Vec<Focus> {
        [
            Focus::Sidebar,
            Focus::Transcript,
            Focus::Composer,
            Focus::Terminal,
        ]
        .into_iter()
        .filter(|focus| self.focus_is_visible(*focus))
        .collect()
    }

    fn focus_permission_prompt(&mut self) {
        if self.permission_pending()
            && self.focus == Focus::Composer
            && composer::is_empty(&self.composer)
        {
            self.focus_after_permission = Some(Focus::Composer);
            self.focus = Focus::Transcript;
        }
    }
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("app.quit", "Quit Hyperlattice"),
        ("session.new", "Session: new session"),
        ("session.next", "Session: next"),
        ("session.prev", "Session: previous"),
        ("session.select", "Session: switch"),
        ("session.rename", "Session: rename"),
        ("session.archive", "Session: archive"),
        ("session.delete", "Session: delete"),
        ("session.copyPath", "Session: copy the working directory"),
        ("project.add", "Project: add a directory"),
        ("project.select", "Project: switch"),
        ("project.remove", "Project: remove"),
        ("project.openInEditor", "Project: open in your editor"),
        ("turn.cancel", "Turn: cancel"),
        ("permission.allowOnce", "Permission: allow once"),
        ("permission.allowAlways", "Permission: always allow"),
        ("permission.reject", "Permission: reject"),
        ("focus.next", "Focus: next pane"),
        ("focus.prev", "Focus: previous pane"),
        ("focus.sidebar", "Focus: sidebar"),
        ("focus.transcript", "Focus: transcript"),
        ("focus.composer", "Focus: composer"),
        ("focus.terminal", "Focus: terminal"),
        ("usage.open", "Usage: open the full screen"),
        ("usage.refresh", "Usage: refresh every account"),
        ("accounts.open", "Accounts: open the account manager"),
    ]
    .into_iter()
    .map(|(id, title)| CommandSpec::new(id, title))
    .collect()
}

pub fn update(state: &mut AppState, action: Action) -> Vec<Effect> {
    let mut effects = Vec::new();
    run(state, action, &mut effects);
    let terminal_before = state.layout.terminal;
    state.relayout();
    if state.layout.terminal != terminal_before {
        let resized = Action::Terminal(terminal::Msg::Layout(state.layout.terminal));
        run(state, resized, &mut effects);
        state.relayout();
    }
    effects
}

fn run(state: &mut AppState, action: Action, effects: &mut Vec<Effect>) {
    let mut queue = VecDeque::from([action]);
    while let Some(action) = queue.pop_front() {
        for follow_up in step(state, action, effects).into_iter().rev() {
            queue.push_front(follow_up);
        }
    }
}

fn step(state: &mut AppState, action: Action, effects: &mut Vec<Effect>) -> Vec<Action> {
    match action {
        Action::Key(key) => on_key(state, key),
        Action::Mouse(mouse) => on_mouse(state, mouse),
        Action::Paste(text) => on_paste(state, text),
        Action::Resize(width, height) => {
            state.size = (width, height);
            Vec::new()
        }
        Action::Tick(now) => {
            state.model.now = now;
            notices::update(&mut state.notices, notices::Msg::Tick, &cx!(state))
        }
        Action::Engine(event) => on_engine(state, event),
        Action::Command(command) => on_command(state, command),
        Action::Sidebar(msg) => sidebar::update(&mut state.sidebar, msg, &cx!(state)),
        Action::Header(msg) => header::update(msg, &cx!(state)),
        Action::Transcript(msg) => transcript::update(&mut state.transcript, msg, &cx!(state)),
        Action::Composer(msg) => composer::update(&mut state.composer, msg, &cx!(state)),
        Action::Palette(msg) => palette::update(&mut state.palette, msg, &cx!(state)),
        Action::Picker(msg) => picker::update(&mut state.picker, msg, &cx!(state)),
        Action::Terminal(msg) => terminal::update(&mut state.terminal, msg, &cx!(state)),
        Action::Settings(msg) => settings::update(&mut state.settings, msg, &cx!(state)),
        Action::Notices(msg) => notices::update(&mut state.notices, msg, &cx!(state)),
        Action::Focus(focus) => {
            if state.focus_is_visible(focus) || focus == Focus::Terminal {
                state.focus = focus;
            }
            Vec::new()
        }
        Action::SelectSession(session) => select_session(state, session),
        Action::SubmitPrompt {
            session,
            text,
            attachments,
        } => {
            state
                .model
                .transcripts
                .entry(session)
                .or_default()
                .push_user(&text);
            state.model.status.insert(session, SessionStatus::Running);
            effects.push(Effect::Engine(EngineCommand::Prompt {
                session,
                text,
                attachments,
            }));
            if state.model.active == Some(session) {
                vec![Action::Transcript(transcript::Msg::Follow)]
            } else {
                Vec::new()
            }
        }
        Action::OpenPicker(spec) => {
            picker::update(&mut state.picker, picker::Msg::Open(spec), &cx!(state))
        }
        Action::Picked { purpose, value } => on_picked(state, purpose, value),
        Action::Notify(notice) => {
            notices::update(&mut state.notices, notices::Msg::Push(notice), &cx!(state))
        }
        Action::Clipboard(Clip::Text(text)) => on_paste(state, text),
        Action::Clipboard(Clip::Image(attachment)) => {
            vec![Action::Composer(composer::Msg::Attach(attachment))]
        }
        Action::ThemeLoaded { name, theme } => {
            state.theme = theme;
            state.theme_pref = Some(name);
            effects.push(Effect::SavePrefs);
            Vec::new()
        }
        Action::Effect(effect) => {
            effects.push(effect);
            Vec::new()
        }
    }
}

fn on_key(state: &mut AppState, key: KeyEvent) -> Vec<Action> {
    let bound = state.keymap.resolve(&key, &state.when_context()).cloned();
    if let Some(command) = &bound
        && command.id == "app.quit"
    {
        return vec![Action::Command(command.clone())];
    }
    if settings::captures_input(&state.settings) {
        return vec![Action::Settings(settings::Msg::Key(key))];
    }
    if palette::captures_input(&state.palette) {
        return vec![Action::Palette(palette::Msg::Key(key))];
    }
    if picker::captures_input(&state.picker) {
        return vec![Action::Picker(picker::Msg::Key(key))];
    }
    if sidebar::captures_input(&state.sidebar) {
        return vec![Action::Sidebar(sidebar::Msg::Key(key))];
    }
    if composer::captures_input(&state.composer) {
        return vec![Action::Composer(composer::Msg::Key(key))];
    }
    if let Some(command) = bound {
        return vec![Action::Command(command)];
    }
    vec![match state.focus {
        Focus::Sidebar => Action::Sidebar(sidebar::Msg::Key(key)),
        Focus::Transcript => Action::Transcript(transcript::Msg::Key(key)),
        Focus::Composer => Action::Composer(composer::Msg::Key(key)),
        Focus::Terminal => Action::Terminal(terminal::Msg::Key(key)),
    }]
}

fn on_mouse(state: &mut AppState, mouse: MouseEvent) -> Vec<Action> {
    if settings::captures_input(&state.settings) {
        return vec![Action::Settings(settings::Msg::Mouse(mouse))];
    }
    if palette::captures_input(&state.palette) {
        return vec![Action::Palette(palette::Msg::Mouse(mouse))];
    }
    if picker::captures_input(&state.picker) {
        return vec![Action::Picker(picker::Msg::Mouse(mouse))];
    }
    if sidebar::captures_input(&state.sidebar) {
        return vec![Action::Sidebar(sidebar::Msg::Mouse(mouse))];
    }
    if composer::captures_input(&state.composer) {
        return vec![Action::Composer(composer::Msg::Mouse(mouse))];
    }
    let layout = state.layout;
    let at = |area: Rect| ui::contains(area, mouse.column, mouse.row);
    let (focus, action) = if layout.sidebar.is_some_and(at) {
        (
            Some(Focus::Sidebar),
            Action::Sidebar(sidebar::Msg::Mouse(mouse)),
        )
    } else if at(layout.header) {
        (None, Action::Header(header::Msg::Mouse(mouse)))
    } else if at(layout.transcript) {
        (
            Some(Focus::Transcript),
            Action::Transcript(transcript::Msg::Mouse(mouse)),
        )
    } else if at(layout.composer) || at(layout.footer) {
        (
            Some(Focus::Composer),
            Action::Composer(composer::Msg::Mouse(mouse)),
        )
    } else if layout.terminal.is_some_and(at) {
        (
            Some(Focus::Terminal),
            Action::Terminal(terminal::Msg::Mouse(mouse)),
        )
    } else {
        return Vec::new();
    };
    let mut actions = Vec::new();
    if matches!(mouse.kind, MouseEventKind::Down(_)) {
        actions.extend(focus.map(Action::Focus));
    }
    actions.push(action);
    actions
}

fn on_paste(state: &mut AppState, text: String) -> Vec<Action> {
    vec![if settings::captures_input(&state.settings) {
        Action::Settings(settings::Msg::Paste(text))
    } else if palette::captures_input(&state.palette) {
        Action::Palette(palette::Msg::Paste(text))
    } else if picker::captures_input(&state.picker) {
        Action::Picker(picker::Msg::Paste(text))
    } else if state.focus == Focus::Terminal {
        Action::Terminal(terminal::Msg::Paste(text))
    } else {
        Action::Composer(composer::Msg::Paste(text))
    }]
}

fn notice(level: NoticeLevel, text: impl Into<String>) -> Action {
    Action::Notify(Notice {
        level,
        text: text.into(),
    })
}

fn on_engine(state: &mut AppState, event: EngineEvent) -> Vec<Action> {
    let mut follow_ups = Vec::new();
    let active = state.model.active;
    let title = |session: SessionId| {
        state
            .model
            .session(session)
            .map_or_else(|| "A session".to_owned(), |meta| meta.title.clone())
    };
    let mut touches_active = false;
    match &event {
        EngineEvent::Notice(notice) => follow_ups.push(Action::Notify(notice.clone())),
        EngineEvent::SessionUpserted(meta)
            if state.select_created_session && state.model.session(meta.id).is_none() =>
        {
            state.select_created_session = false;
            follow_ups.push(Action::SelectSession(meta.id));
        }
        EngineEvent::History { session, .. } => touches_active = active == Some(*session),
        EngineEvent::SessionRemoved(session) => {
            follow_ups.push(Action::Composer(composer::Msg::SessionRemoved(*session)));
        }
        EngineEvent::Agent { session, event } => {
            touches_active = active == Some(*session);
            match event {
                AgentEvent::TurnEnded(reason) => {
                    follow_ups.push(Action::Composer(composer::Msg::TurnEnded(*session)));
                    if !touches_active && *reason == StopReason::EndTurn {
                        follow_ups.push(notice(
                            NoticeLevel::Success,
                            format!("{} finished", title(*session)),
                        ));
                    }
                }
                AgentEvent::Error(_) if !touches_active => follow_ups.push(notice(
                    NoticeLevel::Error,
                    format!("{} failed", title(*session)),
                )),
                _ => {}
            }
        }
        _ => {}
    }
    let is_snapshot = matches!(event, EngineEvent::Snapshot(_));
    state.model.apply(event);
    if is_snapshot && state.model.active.is_none() {
        let restored = state
            .restore_session
            .take()
            .filter(|session| state.model.session(*session).is_some())
            .or_else(|| state.model.sessions_in_sidebar_order().first().copied());
        follow_ups.extend(restored.map(Action::SelectSession));
    }
    if touches_active {
        state.focus_permission_prompt();
        if !state.permission_pending()
            && let Some(focus) = state.focus_after_permission.take()
            && state.focus == Focus::Transcript
        {
            state.focus = focus;
        }
    }
    follow_ups
}

fn select_session(state: &mut AppState, session: SessionId) -> Vec<Action> {
    if state.model.session(session).is_none() {
        return Vec::new();
    }
    state.model.active = Some(session);
    state.model.unread.remove(&session);
    state.focus_after_permission = None;
    state.focus = Focus::Composer;
    state.focus_permission_prompt();
    vec![
        Action::Transcript(transcript::Msg::SessionChanged),
        Action::Composer(composer::Msg::SessionChanged),
        Action::Sidebar(sidebar::Msg::Reveal(session)),
        Action::Effect(Effect::SavePrefs),
    ]
}

fn on_command(state: &mut AppState, command: Command) -> Vec<Action> {
    match command.namespace() {
        "sidebar" => vec![Action::Sidebar(sidebar::Msg::Command(command))],
        "transcript" => vec![Action::Transcript(transcript::Msg::Command(command))],
        "composer" => vec![Action::Composer(composer::Msg::Command(command))],
        "palette" => vec![Action::Palette(palette::Msg::Command(command))],
        "terminal" => vec![Action::Terminal(terminal::Msg::Command(command))],
        "settings" => vec![Action::Settings(settings::Msg::Command(command))],
        "notices" => vec![Action::Notices(notices::Msg::Command(command))],
        _ => app_command(state, command),
    }
}

fn target_session(state: &AppState, command: &Command) -> Option<SessionId> {
    match &command.arg {
        Some(arg) => arg.parse().ok(),
        None => state.model.active,
    }
}

fn target_project(state: &AppState, command: &Command) -> Option<ProjectId> {
    match &command.arg {
        Some(arg) => arg.parse().ok(),
        None => state
            .model
            .active_session()
            .map(|session| session.project)
            .or_else(|| state.model.projects_newest_first().first().map(|p| p.id)),
    }
}

fn confirm(title: String, value: &str, label: &str, purpose: Purpose) -> Action {
    Action::OpenPicker(picker::Spec {
        title,
        kind: picker::Kind::List(vec![
            picker::Item::new("cancel", "Cancel"),
            picker::Item::new(value, label),
        ]),
        purpose,
    })
}

fn app_command(state: &mut AppState, command: Command) -> Vec<Action> {
    let engine = |command: EngineCommand| Action::Effect(Effect::Engine(command));
    let sessions = || state.model.sessions_in_sidebar_order();
    let step_session = |offset: isize| {
        let sessions = sessions();
        let count = sessions.len() as isize;
        let current = state
            .model
            .active
            .and_then(|active| sessions.iter().position(|id| *id == active));
        let next = match current {
            Some(index) => (index as isize + offset).rem_euclid(count.max(1)) as usize,
            None => 0,
        };
        sessions.get(next).copied().map(Action::SelectSession)
    };
    let actions: Option<Vec<Action>> = match command.id.as_str() {
        "app.quit" => Some(vec![Action::Effect(Effect::Quit)]),
        "session.new" => target_project(state, &command).map(|project| {
            let preferred = settings::default_account(&state.settings);
            let mut accounts: Vec<_> = state.model.accounts.iter().collect();
            accounts.sort_by_key(|account| Some(account.id) != preferred);
            let items = accounts
                .into_iter()
                .map(|account| {
                    picker::Item::new(account.id.to_string(), account.display_name())
                        .detail(state.model.usage_summary(account.id))
                })
                .collect();
            vec![Action::OpenPicker(picker::Spec {
                title: "New session: choose an account".into(),
                kind: picker::Kind::List(items),
                purpose: Purpose::NewSession { project },
            })]
        }),
        "session.next" => step_session(1).map(|action| vec![action]),
        "session.prev" => step_session(-1).map(|action| vec![action]),
        "session.select" => command
            .arg
            .as_deref()
            .and_then(|arg| {
                arg.parse::<SessionId>().ok().or_else(|| {
                    let position = arg.parse::<usize>().ok()?.checked_sub(1)?;
                    sessions().get(position).copied()
                })
            })
            .map(|session| vec![Action::SelectSession(session)]),
        "project.select" => target_project(state, &command)
            .filter(|&id| state.model.project(id).is_some())
            .map(|project| match state.model.sessions_of(project).first() {
                Some(session) => vec![Action::SelectSession(session.id)],
                None => vec![Action::Command(Command::with_arg(
                    "session.new",
                    project.to_string(),
                ))],
            }),
        "session.rename" => target_session(state, &command).map(|session| {
            vec![Action::OpenPicker(picker::Spec {
                title: "Rename session".into(),
                kind: picker::Kind::Input {
                    initial: state
                        .model
                        .session(session)
                        .map(|meta| meta.title.clone())
                        .unwrap_or_default(),
                },
                purpose: Purpose::RenameSession(session),
            })]
        }),
        "session.archive" => target_session(state, &command)
            .map(|session| vec![engine(EngineCommand::ArchiveSession { session })]),
        "session.delete" => target_session(state, &command).map(|session| {
            let title = state
                .model
                .session(session)
                .map(|meta| meta.title.clone())
                .unwrap_or_default();
            vec![confirm(
                format!("Delete \"{title}\"?"),
                "delete",
                "Delete the session",
                Purpose::DeleteSession(session),
            )]
        }),
        "session.copyPath" => target_session(state, &command)
            .and_then(|session| state.model.session(session))
            .map(|meta| {
                vec![Action::Effect(Effect::CopyText(
                    meta.cwd.to_string_lossy().into_owned(),
                ))]
            }),
        "project.add" => Some(vec![Action::OpenPicker(picker::Spec {
            title: "Add a project directory".into(),
            kind: picker::Kind::Input {
                initial: String::new(),
            },
            purpose: Purpose::AddProject,
        })]),
        "project.remove" => target_project(state, &command).map(|project| {
            let name = state
                .model
                .project(project)
                .map(|project| project.name.clone())
                .unwrap_or_default();
            vec![confirm(
                format!("Remove \"{name}\" from Hyperlattice?"),
                "remove",
                "Remove the project",
                Purpose::RemoveProject(project),
            )]
        }),
        "project.openInEditor" => target_project(state, &command)
            .and_then(|project| state.model.project(project))
            .map(|project| vec![Action::Effect(Effect::OpenInEditor(project.root.clone()))]),
        "turn.cancel" => state
            .model
            .active
            .filter(|session| state.model.turn_running(*session))
            .map(|session| vec![engine(EngineCommand::CancelTurn { session })]),
        "permission.allowOnce" => Some(answer_permission(state, &[PermissionKind::AllowOnce])),
        "permission.allowAlways" => Some(answer_permission(state, &[PermissionKind::AllowAlways])),
        "permission.reject" => Some(answer_permission(
            state,
            &[PermissionKind::RejectOnce, PermissionKind::RejectAlways],
        )),
        "focus.next" | "focus.prev" => {
            let ring = state.focus_ring();
            let at = ring
                .iter()
                .position(|focus| *focus == state.focus)
                .unwrap_or(0);
            let offset = if command.id == "focus.next" {
                1
            } else {
                ring.len() - 1
            };
            Some(vec![Action::Focus(ring[(at + offset) % ring.len()])])
        }
        "focus.sidebar" => Some(vec![Action::Focus(Focus::Sidebar)]),
        "focus.transcript" => Some(vec![Action::Focus(Focus::Transcript)]),
        "focus.composer" => Some(vec![Action::Focus(Focus::Composer)]),
        "focus.terminal" => Some(vec![Action::Focus(Focus::Terminal)]),
        "usage.open" => Some(vec![Action::Settings(settings::Msg::Open(
            settings::Page::Usage,
        ))]),
        "usage.refresh" => Some(vec![engine(EngineCommand::RefreshUsage { account: None })]),
        "accounts.open" => Some(vec![Action::Settings(settings::Msg::Open(
            settings::Page::Accounts,
        ))]),
        _ => Some(vec![notice(
            NoticeLevel::Warning,
            format!("Unknown command: {}", command.id),
        )]),
    };
    actions.unwrap_or_default()
}

fn answer_permission(state: &mut AppState, kinds: &[PermissionKind]) -> Vec<Action> {
    let Some(session) = state.model.active else {
        return Vec::new();
    };
    let Some(transcript) = state.model.transcripts.get_mut(&session) else {
        return Vec::new();
    };
    let Some(prompt) = transcript.pending_permission() else {
        return Vec::new();
    };
    let Some(option) = kinds
        .iter()
        .find_map(|kind| prompt.options.iter().find(|option| option.kind == *kind))
    else {
        return vec![notice(
            NoticeLevel::Warning,
            "This request does not offer that answer.",
        )];
    };
    let (request, option) = (prompt.id.clone(), option.id.clone());
    transcript.answer_permission(&request, &option);
    if let Some(focus) = state.focus_after_permission.take() {
        state.focus = focus;
    }
    vec![Action::Effect(Effect::Engine(
        EngineCommand::RespondPermission {
            session,
            request,
            option,
        },
    ))]
}

fn on_picked(state: &mut AppState, purpose: Purpose, value: String) -> Vec<Action> {
    let engine = |command: EngineCommand| vec![Action::Effect(Effect::Engine(command))];
    match purpose {
        Purpose::NewSession { project } => match value.parse() {
            Ok(account) => {
                state.select_created_session = true;
                engine(EngineCommand::CreateSession { account, project })
            }
            Err(_) => Vec::new(),
        },
        Purpose::RenameSession(session) if !value.is_empty() => {
            engine(EngineCommand::RenameSession {
                session,
                title: value,
            })
        }
        Purpose::DeleteSession(session) if value == "delete" => {
            engine(EngineCommand::DeleteSession { session })
        }
        Purpose::AddProject if !value.is_empty() => engine(EngineCommand::AddProject {
            root: PathBuf::from(value),
        }),
        Purpose::RemoveProject(project) if value == "remove" => {
            engine(EngineCommand::RemoveProject { project })
        }
        Purpose::SessionSetting { session, kind } => engine(EngineCommand::SetSessionConfig {
            session,
            setting: match kind {
                SettingKind::Model => SessionSetting::Model(value),
                SettingKind::Effort => SessionSetting::Effort(value),
                SettingKind::Mode => SessionSetting::Mode(value),
                SettingKind::Permission => SessionSetting::Permission(value),
            },
        }),
        Purpose::Module { owner, tag } => match owner {
            "composer" => vec![Action::Composer(composer::Msg::Picked { tag, value })],
            "settings" => vec![Action::Settings(settings::Msg::Picked { tag, value })],
            _ => Vec::new(),
        },
        Purpose::RenameSession(_)
        | Purpose::DeleteSession(_)
        | Purpose::AddProject
        | Purpose::RemoveProject(_) => Vec::new(),
    }
}

pub fn view(state: &AppState, frame: &mut Frame) {
    let layout = &state.layout;
    if frame.area() != layout.area {
        return;
    }
    let cx = ViewCx {
        model: &state.model,
        theme: &state.theme,
        themes: &state.themes,
        layout,
        commands: &state.commands,
        keymap: &state.keymap,
        focus: state.focus,
    };
    let buf = frame.buffer_mut();
    buf.set_style(layout.area, state.theme.pair(Role::Text, Role::Bg));
    let shown = |area: &Rect| !area.is_empty();
    if let Some(area) = layout.sidebar.filter(shown) {
        sidebar::view(&state.sidebar, &cx, area, buf);
    }
    if shown(&layout.header) {
        header::view(&cx, layout.header, buf);
    }
    if shown(&layout.transcript) {
        transcript::view(&state.transcript, &cx, layout.transcript, buf);
    }
    if shown(&layout.composer) {
        composer::view(&state.composer, &cx, layout.composer, buf);
    }
    if shown(&layout.footer) {
        composer::view_footer(&state.composer, &cx, layout.footer, buf);
    }
    if let Some(area) = layout.terminal.filter(shown) {
        terminal::view(&state.terminal, &cx, area, buf);
    }
    if !shown(&layout.area) {
        return;
    }
    composer::view_overlay(&state.composer, &cx, layout.area, buf);
    sidebar::view_overlay(&state.sidebar, &cx, layout.area, buf);
    picker::view_overlay(&state.picker, &cx, layout.area, buf);
    palette::view_overlay(&state.palette, &cx, layout.area, buf);
    settings::view_overlay(&state.settings, &cx, layout.area, buf);
    notices::view_overlay(&state.notices, &cx, layout.area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{booted, press, render, type_text};
    use hl_core::RequestId;

    #[test]
    fn startup_selects_the_newest_session_and_focuses_its_permission_prompt() {
        let state = booted(100, 30);
        let active = state.model.active_session().expect("a session is selected");
        assert_eq!(active.title, "fix-auth-bug");
        assert_eq!(state.focus, Focus::Transcript);
        assert!(state.when_context().get("permissionPending"));
    }

    #[test]
    fn answering_a_permission_prompt_tells_the_engine_and_returns_focus() {
        let mut state = booted(100, 30);
        let session = state.model.active.unwrap();
        let effects = press(&mut state, "y");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::RespondPermission {
                session,
                request: RequestId::new("turn0-permission"),
                option: "allow-once".into(),
            })]
        );
        assert_eq!(state.focus, Focus::Composer);
        assert!(!state.when_context().get("permissionPending"));
    }

    #[test]
    fn enter_sends_the_message_and_a_second_message_waits_in_the_queue() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active.unwrap();
        assert_eq!(state.model.active_session().unwrap().title, "refactor-db");
        type_text(&mut state, "first");
        let effects = press(&mut state, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "first".into(),
                attachments: Vec::new(),
            })]
        );
        type_text(&mut state, "second");
        assert_eq!(press(&mut state, "enter"), Vec::new());
        assert_eq!(composer::queued(&state.composer, session), 1);

        let effects = update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(StopReason::EndTurn),
            }),
        );
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "second".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn a_new_session_asks_for_an_account_and_is_selected_when_it_arrives() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        press(&mut state, "ctrl+n");
        assert!(picker::captures_input(&state.picker));
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        let [Effect::Engine(EngineCommand::CreateSession { account, project })] = effects[..]
        else {
            panic!("expected one CreateSession, got {effects:?}");
        };
        assert_eq!(state.model.account(account).unwrap().label, "work");
        let created = hl_core::SessionMeta {
            id: SessionId::from_u128(0xF00),
            account,
            project,
            title: "New session".into(),
            cwd: PathBuf::from("/tmp"),
            branch: None,
            updated_at: state.model.now,
            archived: false,
        };
        update(
            &mut state,
            Action::Engine(EngineEvent::SessionUpserted(created)),
        );
        assert_eq!(state.model.active, Some(SessionId::from_u128(0xF00)));
    }

    #[test]
    fn the_sidebar_toggle_changes_the_layout_and_saves_prefs() {
        let mut state = booted(100, 30);
        assert!(state.layout.sidebar.is_some());
        assert_eq!(press(&mut state, "ctrl+b"), vec![Effect::SavePrefs]);
        assert!(state.layout.sidebar.is_none());
        assert!(!state.prefs().sidebar_open);
    }

    #[test]
    fn layout_snapshots() {
        insta::assert_snapshot!("layout_60", render(&booted(60, 30)));
        insta::assert_snapshot!("layout_100", render(&booted(100, 30)));
        insta::assert_snapshot!("layout_160", render(&booted(160, 30)));
    }

    #[test]
    fn quit_works_while_an_overlay_is_open() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+k");
        assert!(palette::captures_input(&state.palette));
        assert_eq!(press(&mut state, "ctrl+q"), vec![Effect::Quit]);
    }

    #[test]
    fn output_in_a_background_session_marks_it_unread() {
        let mut state = booted(100, 30);
        let background = state.model.sessions_in_sidebar_order()[1];
        update(
            &mut state,
            Action::Engine(EngineEvent::Agent {
                session: background,
                event: AgentEvent::TextDelta("more".into()),
            }),
        );
        assert_eq!(
            state.model.mark(background),
            crate::model::StatusMark::Unread
        );
        update(&mut state, Action::SelectSession(background));
        assert_eq!(state.model.mark(background), crate::model::StatusMark::Idle);
    }

    #[test]
    fn every_width_renders_the_active_session() {
        for width in [20, 60, 100, 160] {
            let state = booted(width, 30);
            let screen = render(&state);
            assert!(screen.contains("fix-auth-bug"), "width {width}:\n{screen}");
        }
    }

    #[test]
    fn no_terminal_size_panics_with_any_overlay_open() {
        let overlays: [&[&str]; 8] = [
            &[],
            &["ctrl+k"],
            &["ctrl+n"],
            &["ctrl+j"],
            &["ctrl+u"],
            &["ctrl+b", "ctrl+shift+n"],
            &["alt+2", "/"],
            &["alt+2", "f6", "shift+f10"],
        ];
        for keys in overlays {
            for width in (0..=170).step_by(5) {
                for height in 0..=14 {
                    let mut state = booted(width, height);
                    for key in keys {
                        press(&mut state, key);
                    }
                    type_text(&mut state, "x");
                    render(&state);
                }
            }
        }
    }
}

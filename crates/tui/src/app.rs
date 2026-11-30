use crate::clipboard::Clip;
use crate::commands::{Command, CommandSpec, Registry};
use crate::keymap::{Keymap, WhenContext};
use crate::layout::{self, Layout, LayoutInput};
use crate::model::Model;
use crate::picker::{self, Purpose, ReviewInputKind, SettingKind};
use crate::prefs::Prefs;
use crate::theme::{Role, Theme};
use crate::{
    composer, dialog, header, help, inspector, notices, palette, review, settings, sidebar,
    terminal, transcript, ui,
};
use chrono::{DateTime, Utc};
use hl_core::{
    AccountId, AgentEvent, Attachment, EngineCommand, EngineEvent, LoginMethod, NativeLaunch,
    Notice, NoticeLevel, PermissionKind, PlanDecision, ProjectId, RequestId, RevertScope,
    ReviewTarget, SessionId, SessionSetting, SessionStatus, StopReason,
};
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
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
    Dialog(dialog::Msg),
    Inspector(inspector::Msg),
    Palette(palette::Msg),
    Picker(picker::Msg),
    Terminal(terminal::Msg),
    Settings(settings::Msg),
    Review(review::Msg),
    Notices(notices::Msg),
    Help(help::Msg),
    Focus(Focus),
    SelectSession(SessionId),
    SubmitPrompt {
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
    },
    SteerTurn {
        session: SessionId,
        text: String,
        attachments: Vec<Attachment>,
    },
    AnswerQuestion {
        session: SessionId,
        request: RequestId,
        answers: Vec<(String, String)>,
    },
    AnswerPlan {
        session: SessionId,
        request: RequestId,
        decision: PlanDecision,
    },
    InsertComposerText(String),
    ShellCompleted {
        session: SessionId,
        command: String,
        output: String,
        exit_code: Option<i32>,
    },
    GitBranches {
        session: SessionId,
        cwd: PathBuf,
        current: Option<String>,
        branches: Vec<String>,
    },
    GitBranchChanged {
        session: SessionId,
        branch: String,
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
pub enum GitAction {
    ListBranches {
        session: SessionId,
        cwd: PathBuf,
    },
    CheckoutBranch {
        session: SessionId,
        cwd: PathBuf,
        branch: String,
        create: bool,
    },
    Commit {
        cwd: PathBuf,
        message: String,
    },
    Push {
        cwd: PathBuf,
    },
    CreatePr {
        cwd: PathBuf,
        title: String,
    },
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
    Review(review::Request),
    LoadInspector(inspector::Request),
    RunInTerminal {
        cwd: Option<PathBuf>,
        command: String,
    },
    RunShellCommand {
        session: SessionId,
        cwd: PathBuf,
        command: String,
    },
    EditInExternalEditor {
        initial: String,
    },
    ExportTranscript {
        path: PathBuf,
        content: String,
    },
    Git(GitAction),
    ListProjectFiles {
        session: SessionId,
        cwd: PathBuf,
    },
    Launch(NativeLaunch),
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
    pub dialog: dialog::State,
    pub inspector: inspector::State,
    pub palette: palette::State,
    pub picker: picker::State,
    pub terminal: terminal::State,
    pub settings: settings::State,
    pub review: review::State,
    pub notices: notices::State,
    pub help: help::State,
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
        let mut composer = composer::State::default();
        composer::apply_prefs(&mut composer, &options.prefs);
        let mut transcript = transcript::State::default();
        transcript::apply_prefs(&mut transcript, &options.prefs);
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
            transcript,
            composer,
            dialog: dialog::State::default(),
            inspector: inspector::State::default(),
            palette: palette::State::default(),
            picker: picker::State::default(),
            terminal: terminal::State::new(options.actions),
            settings,
            review: review::State::default(),
            notices: notices::State::default(),
            help: help::State::default(),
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
        composer::write_prefs(&self.composer, &mut prefs);
        transcript::write_prefs(&self.transcript, &mut prefs);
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
        context.set("overlayOpen", self.captures_input());
        context.set(
            "turnRunning",
            self.model
                .active
                .is_some_and(|session| self.model.turn_running(session)),
        );
        context.set("permissionPending", self.permission_pending());
        context.set(
            "vimInsert",
            self.focus == Focus::Composer && composer::is_vim_insert(&self.composer),
        );
        context
    }

    fn captures_input(&self) -> bool {
        help::captures_input(&self.help)
            || settings::captures_input(&self.settings)
            || dialog::captures_input(&self.dialog)
            || inspector::captures_input(&self.inspector)
            || palette::captures_input(&self.palette)
            || picker::captures_input(&self.picker)
            || sidebar::captures_input(&self.sidebar)
            || composer::captures_input(&self.composer)
            || review::captures_input(&self.review)
            || transcript::captures_input(&self.transcript)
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
            composer_lines: composer::wrapped_height(
                &self.composer,
                layout::chat_width(self.size.0, sidebar::is_open(&self.sidebar)),
            ),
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
        (
            "session.newWorktree",
            "Session: new session in an isolated Git worktree",
        ),
        ("session.clear", "Session: clear conversation history"),
        ("session.fork", "Session: fork into a new branch session"),
        (
            "session.rewind",
            "Session: rewind conversation/code to a checkpoint",
        ),
        ("session.compact", "Session: compact conversation context"),
        ("session.review", "Session: run AI code review"),
        (
            "session.init",
            "Session: initialize AGENTS.md / CLAUDE.md for this repo",
        ),
        ("session.export", "Session: export transcript to Markdown"),
        ("session.next", "Session: next"),
        ("session.resume", "Session: resume"),
        ("session.prev", "Session: previous"),
        ("session.select", "Session: switch"),
        ("session.rename", "Session: rename"),
        ("session.archive", "Session: archive"),
        ("session.delete", "Session: delete"),
        ("session.copyPath", "Session: copy the working directory"),
        (
            "session.openInCli",
            "Session: continue in the provider's CLI",
        ),
        ("git.branch", "Git: switch or create a branch"),
        ("git.commit", "Git: commit staged changes"),
        ("git.push", "Git: push current branch"),
        ("git.pr", "Git: create a pull request"),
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
        ("accounts.signIn", "Accounts: connect the selected account"),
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
        Action::Dialog(msg) => dialog::update(&mut state.dialog, msg, &cx!(state)),
        Action::Inspector(msg) => inspector::update(&mut state.inspector, msg, &cx!(state)),
        Action::Palette(msg) => palette::update(&mut state.palette, msg, &cx!(state)),
        Action::Picker(msg) => picker::update(&mut state.picker, msg, &cx!(state)),
        Action::Terminal(msg) => terminal::update(&mut state.terminal, msg, &cx!(state)),
        Action::Settings(msg) => settings::update(&mut state.settings, msg, &cx!(state)),
        Action::Review(msg) => review::update(&mut state.review, msg, &cx!(state)),
        Action::Notices(msg) => notices::update(&mut state.notices, msg, &cx!(state)),
        Action::Help(msg) => help::update(&mut state.help, msg, &cx!(state)),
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
        Action::SteerTurn {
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
            effects.push(Effect::Engine(EngineCommand::SteerTurn {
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
        Action::AnswerQuestion {
            session,
            request,
            answers,
        } => {
            if let Some(transcript) = state.model.transcripts.get_mut(&session) {
                transcript.answer_question(&request, answers.clone());
            }
            effects.push(Effect::Engine(EngineCommand::RespondQuestion {
                session,
                request,
                answers,
            }));
            Vec::new()
        }
        Action::AnswerPlan {
            session,
            request,
            decision,
        } => {
            if let Some(transcript) = state.model.transcripts.get_mut(&session) {
                transcript.answer_plan(&request, decision.clone());
            }
            if matches!(decision, PlanDecision::ApproveAutoAccept) {
                effects.push(Effect::Engine(EngineCommand::SetSessionConfig {
                    session,
                    setting: SessionSetting::Permission("accept-edits".into()),
                }));
            }
            effects.push(Effect::Engine(EngineCommand::RespondPlan {
                session,
                request,
                decision,
            }));
            Vec::new()
        }
        Action::InsertComposerText(text) => {
            vec![Action::Composer(composer::Msg::InsertText(text))]
        }
        Action::ShellCompleted {
            session,
            command,
            output,
            exit_code,
        } => {
            state
                .model
                .transcripts
                .entry(session)
                .or_default()
                .apply(&AgentEvent::ShellOutput {
                    command,
                    output,
                    exit_code,
                });
            if state.model.active == Some(session) {
                vec![Action::Transcript(transcript::Msg::Follow)]
            } else {
                Vec::new()
            }
        }
        Action::GitBranches {
            session,
            cwd,
            current,
            branches,
        } => {
            let mut items = vec![
                picker::Item::new("__new__", "+ Create new branch…")
                    .detail("Create and switch to a new Git branch"),
            ];
            for branch in branches {
                let detail = if current.as_deref() == Some(branch.as_str()) {
                    "Current branch"
                } else {
                    "Switch branch"
                };
                items.push(picker::Item::new(branch.clone(), branch).detail(detail));
            }
            vec![Action::OpenPicker(picker::Spec {
                title: "Git branch".into(),
                kind: picker::Kind::Search {
                    items,
                    initial: String::new(),
                },
                purpose: Purpose::GitBranch { session, cwd },
            })]
        }
        Action::GitBranchChanged { session, branch } => {
            if let Some(meta) = state.model.sessions.iter_mut().find(|s| s.id == session) {
                meta.branch = Some(branch.clone());
            }
            vec![notice(
                NoticeLevel::Success,
                format!("Switched to branch {branch}."),
            )]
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
        Action::Effect(Effect::RunInTerminal { cwd, command }) => {
            vec![Action::Terminal(terminal::Msg::Run { cwd, command })]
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
    let key = if state.captures_input()
        && key.code == KeyCode::Char('c')
        && key.modifiers == KeyModifiers::CONTROL
    {
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
    } else {
        key
    };
    if help::captures_input(&state.help) {
        return vec![Action::Help(help::Msg::Key(key))];
    }
    if settings::captures_input(&state.settings) {
        return vec![Action::Settings(settings::Msg::Key(key))];
    }
    if dialog::captures_input(&state.dialog) {
        return vec![Action::Dialog(dialog::Msg::Key(key))];
    }
    if inspector::captures_input(&state.inspector) {
        return vec![Action::Inspector(inspector::Msg::Key(key))];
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
    if review::captures_input(&state.review) {
        return vec![Action::Review(review::Msg::Key(key))];
    }
    if transcript::captures_input(&state.transcript) {
        return vec![Action::Transcript(transcript::Msg::Key(key))];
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
    if help::captures_input(&state.help) {
        return vec![Action::Help(help::Msg::Mouse(mouse))];
    }
    if settings::captures_input(&state.settings) {
        return vec![Action::Settings(settings::Msg::Mouse(mouse))];
    }
    if dialog::captures_input(&state.dialog) {
        return vec![Action::Dialog(dialog::Msg::Mouse(mouse))];
    }
    if inspector::captures_input(&state.inspector) {
        return vec![Action::Inspector(inspector::Msg::Mouse(mouse))];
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
    if review::captures_input(&state.review) {
        return vec![Action::Review(review::Msg::Mouse(mouse))];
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
    } else if dialog::captures_input(&state.dialog) {
        Action::Dialog(dialog::Msg::Paste(text))
    } else if palette::captures_input(&state.palette) {
        Action::Palette(palette::Msg::Paste(text))
    } else if picker::captures_input(&state.picker) {
        Action::Picker(picker::Msg::Paste(text))
    } else if review::captures_input(&state.review) || inspector::captures_input(&state.inspector) {
        return Vec::new();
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
        EngineEvent::Launch(launch) => {
            follow_ups.push(Action::Effect(Effect::Launch(launch.clone())));
        }
        EngineEvent::LoginLink { account, url } => {
            let name = state.model.account(*account).map_or_else(
                || "the account".to_owned(),
                |account| account.display_name(),
            );
            follow_ups.push(Action::Effect(Effect::CopyText(url.clone())));
            follow_ups.push(notice(
                NoticeLevel::Info,
                format!(
                    "Sign-in link for {name} copied. If the browser picks the wrong account, paste it in a private window"
                ),
            ));
        }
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
                AgentEvent::QuestionRequest {
                    id,
                    title,
                    questions,
                } if touches_active => {
                    follow_ups.push(Action::Dialog(dialog::Msg::OpenQuestion {
                        session: *session,
                        request: id.clone(),
                        title: title.clone(),
                        questions: questions.clone(),
                    }));
                }
                AgentEvent::PlanProposal(proposal) if touches_active => {
                    follow_ups.push(Action::Dialog(dialog::Msg::OpenPlan {
                        session: *session,
                        proposal: proposal.clone(),
                    }));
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
        match state
            .model
            .workspace
            .and_then(|project| new_chat(state, project))
        {
            Some(action) => follow_ups.push(action),
            None => {
                let restored = state
                    .restore_session
                    .take()
                    .filter(|session| state.model.session(*session).is_some())
                    .or_else(|| state.model.sessions_in_sidebar_order().first().copied());
                follow_ups.extend(restored.map(Action::SelectSession));
            }
        }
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

fn new_chat(state: &mut AppState, project: ProjectId) -> Option<Action> {
    let accounts: Vec<AccountId> = state.model.session_accounts().map(|a| a.id).collect();
    let mut recent: Vec<_> = state.model.sessions.iter().collect();
    recent.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
    let account = settings::default_account(&state.settings)
        .filter(|id| accounts.contains(id))
        .or_else(|| {
            recent
                .iter()
                .map(|session| session.account)
                .find(|id| accounts.contains(id))
        })
        .or_else(|| accounts.first().copied())?;
    state.select_created_session = true;
    Some(Action::Effect(Effect::Engine(
        EngineCommand::CreateSession { account, project },
    )))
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
    let mut actions = vec![
        Action::Transcript(transcript::Msg::SessionChanged),
        Action::Composer(composer::Msg::SessionChanged),
        Action::Dialog(dialog::Msg::SessionChanged),
        Action::Sidebar(sidebar::Msg::Reveal(session)),
        Action::Effect(Effect::SavePrefs),
    ];
    if !state.model.transcripts.contains_key(&session) {
        actions.push(Action::Effect(Effect::Engine(EngineCommand::LoadHistory {
            session,
        })));
    }
    actions
}

fn login_item(method: LoginMethod) -> picker::Item {
    let (label, detail) = match method {
        LoginMethod::Terminal => (
            "Sign in with the official CLI",
            "Runs the provider's own login here. Supports device codes",
        ),
        LoginMethod::Browser => (
            "Sign in with the browser",
            "Also copies the link for another browser profile",
        ),
        LoginMethod::Token => (
            "Paste an API key or token",
            "Saved only in this account's profile",
        ),
        LoginMethod::Folder => (
            "Use an existing profile folder",
            "A folder that already holds a login",
        ),
    };
    picker::Item::new(method.id(), label).detail(detail)
}

fn on_command(state: &mut AppState, command: Command) -> Vec<Action> {
    match command.namespace() {
        "sidebar" => vec![Action::Sidebar(sidebar::Msg::Command(command))],
        "transcript" => vec![Action::Transcript(transcript::Msg::Command(command))],
        "composer" => vec![Action::Composer(composer::Msg::Command(command))],
        "dialog" => vec![Action::Dialog(dialog::Msg::Command(command))],
        "inspector" => vec![Action::Inspector(inspector::Msg::Command(command))],
        "palette" => vec![Action::Palette(palette::Msg::Command(command))],
        "terminal" => vec![Action::Terminal(terminal::Msg::Command(command))],
        "settings" => vec![Action::Settings(settings::Msg::Command(command))],
        "review" => vec![Action::Review(review::Msg::Command(command))],
        "notices" => vec![Action::Notices(notices::Msg::Command(command))],
        "help" => vec![Action::Help(help::Msg::Command(command))],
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
            let mut accounts: Vec<_> = state.model.session_accounts().collect();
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
        "session.newWorktree" => target_project(state, &command).map(|project| {
            let preferred = settings::default_account(&state.settings);
            let mut accounts: Vec<_> = state.model.session_accounts().collect();
            accounts.sort_by_key(|account| Some(account.id) != preferred);
            let items = accounts
                .into_iter()
                .map(|account| {
                    picker::Item::new(account.id.to_string(), account.display_name())
                        .detail(state.model.usage_summary(account.id))
                })
                .collect();
            vec![Action::OpenPicker(picker::Spec {
                title: "New worktree session: choose an account".into(),
                kind: picker::Kind::List(items),
                purpose: Purpose::NewWorktreeAccount { project },
            })]
        }),
        "session.clear" => target_session(state, &command).map(|session| {
            vec![
                engine(EngineCommand::ClearSession { session }),
                notice(NoticeLevel::Info, "Cleared conversation history."),
            ]
        }),
        "session.fork" => target_session(state, &command).map(|session| {
            state.select_created_session = true;
            vec![engine(EngineCommand::ForkSession {
                session,
                at_turn: None,
            })]
        }),
        "session.rewind" => target_session(state, &command).map(|session| {
            let checkpoints: Vec<picker::Item> = state
                .model
                .transcripts
                .get(&session)
                .map(|t| {
                    t.checkpoints()
                        .into_iter()
                        .rev()
                        .map(|(turn, text)| {
                            let preview: String = text.lines().next().unwrap_or(text).chars().take(54).collect();
                            picker::Item::new(turn.to_string(), format!("Turn {}: {preview}", turn + 1))
                                .detail("Rewind before this message")
                        })
                        .collect()
                })
                .unwrap_or_default();
            if checkpoints.is_empty() {
                return vec![notice(
                    NoticeLevel::Info,
                    "No conversation checkpoints to rewind to yet.",
                )];
            }
            vec![Action::OpenPicker(picker::Spec {
                title: "Rewind to checkpoint".into(),
                kind: picker::Kind::List(checkpoints),
                purpose: Purpose::RewindTurn { session },
            })]
        }),
        "session.compact" => state.model.active.map(|session| {
            let instructions = command.arg.filter(|arg| !arg.trim().is_empty());
            vec![engine(EngineCommand::CompactSession {
                session,
                instructions,
            })]
        }),
        "session.review" => state.model.active.map(|session| {
            if let Some(arg) = command.arg.filter(|arg| !arg.trim().is_empty()) {
                return vec![engine(EngineCommand::StartReview {
                    session,
                    target: ReviewTarget::Custom(arg),
                })];
            }
            vec![Action::OpenPicker(picker::Spec {
                title: "Code review".into(),
                kind: picker::Kind::List(vec![
                    picker::Item::new("uncommitted", "Review uncommitted changes")
                        .detail("Inspect staged, unstaged, and untracked changes"),
                    picker::Item::new("base", "Review against a base branch…")
                        .detail("Compare current branch against main or another branch"),
                    picker::Item::new("commit", "Review a specific commit…")
                        .detail("Inspect changes introduced by a commit SHA"),
                    picker::Item::new("custom", "Custom review instructions…")
                        .detail("Focus review on specific files or concerns"),
                ]),
                purpose: Purpose::ReviewTarget { session },
            })]
        }),
        "session.init" => state.model.active.map(|session| {
            vec![Action::SubmitPrompt {
                session,
                text: "Analyze this codebase and create or update AGENTS.md / CLAUDE.md with build commands, architecture, test commands, and key conventions.".into(),
                attachments: Vec::new(),
            }]
        }),
        "session.export" => state.model.active_session().map(|meta| {
            let session = meta.id;
            if let Some(arg) = command.arg.filter(|arg| !arg.trim().is_empty()) {
                let path = if PathBuf::from(&arg).is_absolute() {
                    PathBuf::from(arg)
                } else {
                    meta.cwd.join(arg)
                };
                let content = state
                    .model
                    .transcripts
                    .get(&session)
                    .map(|t| t.to_markdown(&meta.title))
                    .unwrap_or_default();
                return vec![Action::Effect(Effect::ExportTranscript { path, content })];
            }
            let slug: String = meta
                .title
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
                .collect();
            let initial = meta
                .cwd
                .join(format!("{slug}.md"))
                .to_string_lossy()
                .into_owned();
            vec![Action::OpenPicker(picker::Spec {
                title: "Export transcript to Markdown file".into(),
                kind: picker::Kind::Input { initial },
                purpose: Purpose::ExportPath { session },
            })]
        }),
        "git.branch" => state.model.active_session().map(|meta| {
            if let Some(arg) = command.arg.filter(|arg| !arg.trim().is_empty()) {
                return vec![Action::Effect(Effect::Git(GitAction::CheckoutBranch {
                    session: meta.id,
                    cwd: meta.cwd.clone(),
                    branch: arg,
                    create: false,
                }))];
            }
            vec![Action::Effect(Effect::Git(GitAction::ListBranches {
                session: meta.id,
                cwd: meta.cwd.clone(),
            }))]
        }),
        "git.commit" => state.model.active_session().map(|meta| {
            if let Some(message) = command.arg.filter(|arg| !arg.trim().is_empty()) {
                return vec![Action::Effect(Effect::Git(GitAction::Commit {
                    cwd: meta.cwd.clone(),
                    message,
                }))];
            }
            vec![Action::OpenPicker(picker::Spec {
                title: "Git commit message".into(),
                kind: picker::Kind::Input {
                    initial: String::new(),
                },
                purpose: Purpose::GitCommit {
                    cwd: meta.cwd.clone(),
                },
            })]
        }),
        "git.push" => state.model.active_session().map(|meta| {
            vec![Action::Effect(Effect::Git(GitAction::Push {
                cwd: meta.cwd.clone(),
            }))]
        }),
        "git.pr" => state.model.active_session().map(|meta| {
            vec![Action::OpenPicker(picker::Spec {
                title: "Create pull request: title".into(),
                kind: picker::Kind::Input {
                    initial: meta.title.clone(),
                },
                purpose: Purpose::GitPrTitle {
                    cwd: meta.cwd.clone(),
                },
            })]
        }),
        "session.next" => step_session(1).map(|action| vec![action]),
        "session.prev" => step_session(-1).map(|action| vec![action]),
        "session.resume" => {
            let items = sessions()
                .into_iter()
                .filter_map(|id| state.model.session(id))
                .map(|session| {
                    let item = picker::Item::new(session.id.to_string(), &session.title);
                    match state.model.project(session.project) {
                        Some(project) => item.detail(&project.name),
                        None => item,
                    }
                })
                .collect();
            Some(vec![Action::OpenPicker(picker::Spec {
                title: "Resume a session".into(),
                kind: picker::Kind::Search {
                    items,
                    initial: String::new(),
                },
                purpose: Purpose::ResumeSession,
            })])
        }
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
        "session.rename" => match &command.arg {
            Some(arg) if arg.parse::<SessionId>().is_err() && !arg.trim().is_empty() => {
                state.model.active.map(|session| {
                    vec![engine(EngineCommand::RenameSession {
                        session,
                        title: arg.trim().to_owned(),
                    })]
                })
            }
            _ => target_session(state, &command).map(|session| {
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
        },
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
        "accounts.signIn" if command.arg.is_none() => {
            Some(vec![Action::Command(Command::new("accounts.open"))])
        }
        "accounts.signIn" => command
            .arg
            .as_deref()
            .and_then(|arg| arg.parse().ok())
            .and_then(|id| state.model.account(id))
            .map(|account| {
                if account.login.is_empty() {
                    return vec![notice(
                        NoticeLevel::Info,
                        format!("{} signs in through its own CLI", account.display_name()),
                    )];
                }
                vec![Action::OpenPicker(picker::Spec {
                    title: format!("Connect {}", account.display_name()),
                    kind: picker::Kind::List(
                        account.login.iter().copied().map(login_item).collect(),
                    ),
                    purpose: Purpose::SignIn(account.id),
                })]
            }),
        "session.openInCli" => target_session(state, &command)
            .map(|session| vec![engine(EngineCommand::OpenInCli { session })]),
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
        Purpose::NewWorktreeAccount { project } => match value.parse() {
            Ok(account) => vec![Action::OpenPicker(picker::Spec {
                title: "New worktree branch name (leave blank to auto-name)".into(),
                kind: picker::Kind::Input {
                    initial: String::new(),
                },
                purpose: Purpose::NewWorktreeBranch { account, project },
            })],
            Err(_) => Vec::new(),
        },
        Purpose::NewWorktreeBranch { account, project } => {
            state.select_created_session = true;
            engine(EngineCommand::CreateWorktreeSession {
                account,
                project,
                branch: (!value.is_empty()).then_some(value),
            })
        }
        Purpose::RewindTurn { session } => match value.parse::<usize>() {
            Ok(turn) => vec![Action::OpenPicker(picker::Spec {
                title: format!("Rewind to turn {}: choose scope", turn + 1),
                kind: picker::Kind::List(vec![
                    picker::Item::new("both", "Restore conversation and code")
                        .detail("Rewind messages and file changes to this checkpoint"),
                    picker::Item::new("conversation", "Restore conversation only")
                        .detail("Keep current files, rewind messages"),
                    picker::Item::new("code", "Restore code only")
                        .detail("Keep conversation, revert file changes"),
                ]),
                purpose: Purpose::RewindScope { session, turn },
            })],
            Err(_) => Vec::new(),
        },
        Purpose::RewindScope { session, turn } => {
            let scope = match value.as_str() {
                "conversation" => RevertScope::ConversationOnly,
                "code" => RevertScope::CodeOnly,
                _ => RevertScope::ConversationAndCode,
            };
            engine(EngineCommand::RevertSession {
                session,
                turn,
                scope,
            })
        }
        Purpose::ReviewTarget { session } => match value.as_str() {
            "uncommitted" => engine(EngineCommand::StartReview {
                session,
                target: ReviewTarget::Uncommitted,
            }),
            "base" => vec![Action::OpenPicker(picker::Spec {
                title: "Base branch to review against".into(),
                kind: picker::Kind::Input {
                    initial: "main".into(),
                },
                purpose: Purpose::ReviewInput {
                    session,
                    kind: ReviewInputKind::BaseBranch,
                },
            })],
            "commit" => vec![Action::OpenPicker(picker::Spec {
                title: "Commit SHA to review".into(),
                kind: picker::Kind::Input {
                    initial: "HEAD".into(),
                },
                purpose: Purpose::ReviewInput {
                    session,
                    kind: ReviewInputKind::Commit,
                },
            })],
            "custom" => vec![Action::OpenPicker(picker::Spec {
                title: "Custom review instructions".into(),
                kind: picker::Kind::Input {
                    initial: String::new(),
                },
                purpose: Purpose::ReviewInput {
                    session,
                    kind: ReviewInputKind::Custom,
                },
            })],
            _ => Vec::new(),
        },
        Purpose::ReviewInput { session, kind } if !value.is_empty() => {
            let target = match kind {
                ReviewInputKind::BaseBranch => ReviewTarget::BaseBranch(value),
                ReviewInputKind::Commit => ReviewTarget::Commit(value),
                ReviewInputKind::Custom => ReviewTarget::Custom(value),
            };
            engine(EngineCommand::StartReview { session, target })
        }
        Purpose::ExportPath { session } if !value.is_empty() => {
            let title = state
                .model
                .session(session)
                .map_or_else(|| "Transcript".to_owned(), |meta| meta.title.clone());
            let content = state
                .model
                .transcripts
                .get(&session)
                .map(|t| t.to_markdown(&title))
                .unwrap_or_default();
            vec![Action::Effect(Effect::ExportTranscript {
                path: PathBuf::from(value),
                content,
            })]
        }
        Purpose::GitBranch { session, cwd } => {
            if value == "__new__" {
                vec![Action::OpenPicker(picker::Spec {
                    title: "Create new Git branch".into(),
                    kind: picker::Kind::Input {
                        initial: String::new(),
                    },
                    purpose: Purpose::GitNewBranch { session, cwd },
                })]
            } else if !value.is_empty() {
                vec![Action::Effect(Effect::Git(GitAction::CheckoutBranch {
                    session,
                    cwd,
                    branch: value,
                    create: false,
                }))]
            } else {
                Vec::new()
            }
        }
        Purpose::GitNewBranch { session, cwd } if !value.is_empty() => {
            vec![Action::Effect(Effect::Git(GitAction::CheckoutBranch {
                session,
                cwd,
                branch: value,
                create: true,
            }))]
        }
        Purpose::GitCommit { cwd } if !value.is_empty() => {
            vec![Action::Effect(Effect::Git(GitAction::Commit {
                cwd,
                message: value,
            }))]
        }
        Purpose::GitPrTitle { cwd } if !value.is_empty() => {
            vec![Action::Effect(Effect::Git(GitAction::CreatePr {
                cwd,
                title: value,
            }))]
        }
        Purpose::ResumeSession => vec![Action::Command(Command::with_arg("session.select", value))],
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
        Purpose::SignIn(account) => match LoginMethod::parse(&value) {
            Some(method @ (LoginMethod::Token | LoginMethod::Folder)) => {
                vec![Action::OpenPicker(picker::Spec {
                    title: if method == LoginMethod::Token {
                        "Paste the API key or token, then press Enter".into()
                    } else {
                        "Type the profile folder path, then press Enter".into()
                    },
                    kind: picker::Kind::Input {
                        initial: String::new(),
                    },
                    purpose: Purpose::SignInValue { account, method },
                })]
            }
            Some(method) => engine(EngineCommand::SignIn {
                account,
                method,
                value: None,
            }),
            None => Vec::new(),
        },
        Purpose::SignInValue { account, method } if !value.is_empty() => {
            engine(EngineCommand::SignIn {
                account,
                method,
                value: Some(value),
            })
        }
        Purpose::RenameSession(_)
        | Purpose::DeleteSession(_)
        | Purpose::AddProject
        | Purpose::RemoveProject(_)
        | Purpose::ReviewInput { .. }
        | Purpose::ExportPath { .. }
        | Purpose::GitNewBranch { .. }
        | Purpose::GitCommit { .. }
        | Purpose::GitPrTitle { .. }
        | Purpose::SignInValue { .. } => Vec::new(),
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
    review::view_overlay(&state.review, &cx, layout.area, buf);
    composer::view_overlay(&state.composer, &cx, layout.area, buf);
    sidebar::view_overlay(&state.sidebar, &cx, layout.area, buf);
    picker::view_overlay(&state.picker, &cx, layout.area, buf);
    palette::view_overlay(&state.palette, &cx, layout.area, buf);
    inspector::view_overlay(&state.inspector, &cx, layout.area, buf);
    dialog::view_overlay(&state.dialog, &cx, layout.area, buf);
    settings::view_overlay(&state.settings, &cx, layout.area, buf);
    help::view_overlay(&state.help, &cx, layout.area, buf);
    notices::view_overlay(&state.notices, &cx, layout.area, buf);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{booted, press, render, type_text};
    use hl_core::RequestId;

    #[test]
    fn startup_opens_a_session_ready_for_input() {
        let state = booted(100, 30);
        let active = state.model.active_session().expect("a session is selected");
        assert_eq!(active.title, "Workspace");
        assert_eq!(state.focus, Focus::Composer);
        assert!(!state.when_context().get("permissionPending"));
    }

    #[test]
    fn answering_a_permission_prompt_tells_the_engine_and_returns_focus() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+3");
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
        press(&mut state, "alt+4");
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
            worktree: false,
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
        assert!(state.layout.sidebar.is_none());
        assert_eq!(press(&mut state, "ctrl+b"), vec![Effect::SavePrefs]);
        assert!(state.layout.sidebar.is_some());
        assert_eq!(press(&mut state, "ctrl+b"), vec![Effect::SavePrefs]);
        assert!(state.layout.sidebar.is_none());
        assert!(!state.prefs().sidebar_open);
    }

    #[test]
    fn layout_snapshots() {
        insta::assert_snapshot!("layout_60", render(&booted(60, 30)));
        let mut compact = booted(100, 30);
        press(&mut compact, "alt+3");
        insta::assert_snapshot!("layout_100", render(&compact));
        let mut expanded = booted(160, 30);
        press(&mut expanded, "alt+3");
        press(&mut expanded, "ctrl+b");
        insta::assert_snapshot!("layout_160", render(&expanded));
    }

    #[test]
    fn quit_works_while_an_overlay_is_open() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+p");
        assert!(palette::captures_input(&state.palette));
        assert_eq!(press(&mut state, "ctrl+q"), vec![Effect::Quit]);
    }

    #[test]
    fn cli_interrupt_and_eof_respect_the_prompt_state() {
        let mut state = booted(100, 30);
        assert_eq!(press(&mut state, "ctrl+d"), vec![Effect::Quit]);

        press(&mut state, "ctrl+p");
        assert!(press(&mut state, "ctrl+d").is_empty());
        assert!(render(&state).contains("Commands"));
        press(&mut state, "ctrl+c");
        assert!(render(&state).contains("Ask Codex work anything"));

        type_text(&mut state, "first line");
        press(&mut state, "ctrl+j");
        type_text(&mut state, "second line");
        let session = state.model.active.unwrap();
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session,
                text: "first line\nsecond line".into(),
                attachments: Vec::new(),
            })],
        );
        type_text(&mut state, "follow-up draft");
        assert_eq!(
            press(&mut state, "ctrl+c"),
            vec![Effect::Engine(EngineCommand::CancelTurn { session })],
        );
        assert!(render(&state).contains("› follow-up draft"));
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
            assert!(screen.contains("Workspace"), "width {width}:\n{screen}");
        }
    }

    #[test]
    fn no_terminal_size_panics_with_any_overlay_open() {
        let overlays: [&[&str]; 14] = [
            &[],
            &["ctrl+p"],
            &["ctrl+n"],
            &["ctrl+t"],
            &["alt+3", "ctrl+u"],
            &["ctrl+b", "ctrl+shift+n"],
            &["/"],
            &["alt+g"],
            &["alt+i"],
            &["ctrl+f"],
            &["ctrl+b", "f6", "shift+f10"],
            &["text:?"],
            &["f6", "text:?"],
            &["text:/mcp", "enter"],
        ];
        for keys in overlays {
            for width in (0..=170).step_by(5) {
                for height in 0..=14 {
                    let mut state = booted(width, height);
                    for key in keys {
                        match key.strip_prefix("text:") {
                            Some(text) => type_text(&mut state, text),
                            None => press(&mut state, key),
                        };
                    }
                    type_text(&mut state, "x");
                    render(&state);
                }
            }
        }
    }

    #[test]
    fn fork_rewind_clear_review_worktree_git_and_session_diffs_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+4");
        let session = state.model.active_session().unwrap().clone();

        type_text(&mut state, "/fork");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::ForkSession {
                session: session.id,
                at_turn: None,
            })]
        );

        type_text(&mut state, "/rewind");
        press(&mut state, "enter");
        assert!(render(&state).contains("Rewind to checkpoint"));
        press(&mut state, "enter");
        assert!(render(&state).contains("Restore conversation and code"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::RevertSession {
                session: session.id,
                turn: 0,
                scope: RevertScope::ConversationAndCode,
            })]
        );

        type_text(&mut state, "/review");
        press(&mut state, "enter");
        assert!(render(&state).contains("Review uncommitted changes"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::StartReview {
                session: session.id,
                target: ReviewTarget::Uncommitted,
            })]
        );

        type_text(&mut state, "/clear");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::ClearSession {
                session: session.id,
            })]
        );

        press(&mut state, "alt+g");
        press(&mut state, "tab");
        assert!(render(&state).contains("Session diffs"));
        press(&mut state, "enter");
        assert!(render(&state).contains("src/auth.rs"));
        press(&mut state, "esc");
        press(&mut state, "esc");

        assert_eq!(
            press(&mut state, "alt+b"),
            vec![Effect::Git(GitAction::ListBranches {
                session: session.id,
                cwd: session.cwd.clone(),
            })]
        );
    }
}

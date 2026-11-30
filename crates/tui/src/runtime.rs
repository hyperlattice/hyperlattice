use crate::app::{self, Action, ActionSender, AppOptions, AppState, Effect};
use crate::clipboard;
use crate::keymap::Keymap;
use crate::paths::Paths;
use crate::prefs::Prefs;
use crate::theme::Theme;
use crate::{composer, settings, terminal as shell};
use chrono::Utc;
use color_eyre::Result;
use futures::StreamExt;
use hl_core::{EngineCommand, EngineEvent, Notice, NoticeLevel, ProviderId};
use hl_engine::EngineHandle;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyEventKind, KeyboardEnhancementFlags, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
    supports_keyboard_enhancement,
};
use std::collections::HashMap;
use std::io::{self, Read, Stdout, Write, stdout};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

const TICK: Duration = Duration::from_millis(200);
const MAX_BATCH: usize = 512;

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

pub fn enter_terminal() -> io::Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    execute!(
        stdout(),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    if supports_keyboard_enhancement().unwrap_or(false) {
        execute!(
            stdout(),
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )?;
        KEYBOARD_ENHANCED.store(true, Ordering::SeqCst);
    }
    Terminal::new(CrosstermBackend::new(stdout()))
}

pub fn restore_terminal() {
    if KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout(), DisableBracketedPaste);
    let _ = execute!(stdout(), DisableMouseCapture);
    let _ = execute!(stdout(), LeaveAlternateScreen);
    let _ = disable_raw_mode();
}

pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

pub async fn run(engine: EngineHandle, paths: Paths) -> Result<()> {
    let prefs = Prefs::load(&paths.prefs());
    let (keymap, keymap_warnings) = Keymap::load(&paths.keybindings());
    let (theme, theme_warnings) = Theme::load(&paths.config, prefs.theme.as_deref());
    let true_color = terminal_supports_true_color();
    let (actions, mut inbox) = mpsc::unbounded_channel::<Action>();

    let mut terminal = enter_terminal()?;
    let size = terminal.size()?;
    let mut state = AppState::new(AppOptions {
        theme: theme.for_terminal(true_color),
        themes: Theme::available(&paths.config),
        keymap,
        prefs,
        size: (size.width, size.height),
        now: Utc::now(),
        actions: actions.clone(),
    });
    for text in keymap_warnings.into_iter().chain(theme_warnings) {
        let _ = actions.send(Action::Notify(Notice {
            level: NoticeLevel::Warning,
            text,
        }));
    }

    tokio::spawn(pump_input(actions.clone()));
    tokio::spawn(pump_engine(engine.events, actions.clone()));
    tokio::spawn(pump_ticks(actions.clone()));

    let result = event_loop(
        &mut terminal,
        &mut state,
        &mut inbox,
        &actions,
        &engine.commands,
        &paths,
        true_color,
    );
    let result = result.await;
    restore_terminal();
    result
}

fn terminal_supports_true_color() -> bool {
    std::env::var("COLORTERM").is_ok_and(|value| {
        value.eq_ignore_ascii_case("truecolor") || value.eq_ignore_ascii_case("24bit")
    }) || std::env::var("TERM").is_ok_and(|value| value.ends_with("-direct"))
        || std::env::var_os("WT_SESSION").is_some_and(|value| !value.is_empty())
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut AppState,
    inbox: &mut mpsc::UnboundedReceiver<Action>,
    actions: &ActionSender,
    engine: &mpsc::UnboundedSender<EngineCommand>,
    paths: &Paths,
    true_color: bool,
) -> Result<()> {
    let mut shells = HashMap::<shell::PaneId, ShellProcess>::new();
    loop {
        let size = terminal.size()?;
        let mut effects = if (size.width, size.height) != state.size {
            app::update(state, Action::Resize(size.width, size.height))
        } else {
            Vec::new()
        };
        terminal.draw(|frame| app::view(state, frame))?;

        let Some(action) = inbox.recv().await else {
            return Ok(());
        };
        effects.extend(app::update(state, action));
        for _ in 0..MAX_BATCH {
            match inbox.try_recv() {
                Ok(action) => effects.extend(app::update(state, action)),
                Err(_) => break,
            }
        }
        for effect in effects {
            let failure = match effect {
                Effect::Quit => {
                    let _ = engine.send(EngineCommand::Shutdown);
                    return Ok(());
                }
                Effect::Engine(command) => {
                    let _ = engine.send(command);
                    None
                }
                Effect::Terminal(operation) => shell_operation(&mut shells, actions, operation),
                Effect::CopyText(text) => clipboard::copy_text(&text).err(),
                Effect::ReadClipboard => match clipboard::read() {
                    Ok(clip) => {
                        let _ = actions.send(Action::Clipboard(clip));
                        None
                    }
                    Err(error) => Some(error),
                },
                Effect::LoadTheme(name) => {
                    let (theme, warnings) = Theme::load(&paths.config, Some(&name));
                    if theme.name == name {
                        let _ = actions.send(Action::ThemeLoaded {
                            name,
                            theme: theme.for_terminal(true_color),
                        });
                    }
                    warnings
                        .into_iter()
                        .reduce(|all, next| format!("{all} {next}"))
                }
                Effect::ListProjectFiles { session, cwd } => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let paths = match project_files(&cwd) {
                            Ok(paths) => paths,
                            Err(error) => {
                                let _ = actions.send(Action::Notify(Notice {
                                    level: NoticeLevel::Warning,
                                    text: format!(
                                        "Could not list files in {}: {error}",
                                        cwd.display()
                                    ),
                                }));
                                return;
                            }
                        };
                        let _ =
                            actions.send(Action::Composer(composer::Msg::Files { session, paths }));
                    });
                    None
                }
                Effect::SavePrefs => state
                    .prefs()
                    .save(&paths.prefs())
                    .err()
                    .map(|error| format!("Could not save preferences: {error}")),
                Effect::ReadProviderVersions => {
                    for provider in ProviderId::ALL {
                        let actions = actions.clone();
                        tokio::spawn(async move {
                            let version = version(provider).await;
                            let _ =
                                actions.send(Action::Settings(settings::Msg::ProviderVersion {
                                    provider,
                                    version,
                                }));
                        });
                    }
                    None
                }
                Effect::OpenInEditor(path) => {
                    let editor = std::env::var_os("VISUAL")
                        .filter(|value| !value.is_empty())
                        .or_else(|| std::env::var_os("EDITOR").filter(|value| !value.is_empty()))
                        .map(PathBuf::from)
                        .unwrap_or_else(|| executable("code"));
                    match tokio::process::Command::new(&editor)
                        .arg(&path)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                    {
                        Ok(mut child) => {
                            tokio::spawn(async move {
                                let _ = child.wait().await;
                            });
                            None
                        }
                        Err(error) => Some(format!(
                            "Could not open {} with {}: {error}",
                            path.display(),
                            editor.display()
                        )),
                    }
                }
            };
            if let Some(text) = failure {
                tracing::warn!("{text}");
                let _ = actions.send(Action::Notify(Notice {
                    level: NoticeLevel::Error,
                    text,
                }));
            }
        }
    }
}

struct ShellProcess {
    input: std::sync::mpsc::Sender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    master: Box<dyn MasterPty + Send>,
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        let _ = self.killer.kill();
    }
}

fn pty_size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn open_shell(
    pane: shell::PaneId,
    cwd: Option<&Path>,
    size: PtySize,
    actions: &ActionSender,
) -> Result<ShellProcess, String> {
    let pty = native_pty_system()
        .openpty(size)
        .map_err(|err| err.to_string())?;
    let mut reader = pty
        .master
        .try_clone_reader()
        .map_err(|err| err.to_string())?;
    let mut writer = pty.master.take_writer().map_err(|err| err.to_string())?;
    let shell_env = if cfg!(windows) { "COMSPEC" } else { "SHELL" };
    let fallback = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    let program = std::env::var_os(shell_env)
        .filter(|program| !program.is_empty())
        .unwrap_or_else(|| fallback.into());
    let mut command = CommandBuilder::new(program);
    command.env("TERM", "xterm-256color");
    if let Some(cwd) = cwd {
        command.cwd(cwd);
    }
    let mut child = pty
        .slave
        .spawn_command(command)
        .map_err(|err| err.to_string())?;
    drop(pty.slave);
    let killer = child.clone_killer();

    let output = actions.clone();
    std::thread::spawn(move || {
        let mut bytes = [0; 8192];
        while let Ok(count) = reader.read(&mut bytes) {
            if count == 0
                || output
                    .send(Action::Terminal(shell::Msg::Output {
                        pane,
                        bytes: bytes[..count].to_vec(),
                    }))
                    .is_err()
            {
                break;
            }
        }
    });
    let (input, queued) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        for bytes in queued {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
    let ended = actions.clone();
    std::thread::spawn(move || {
        let _ = child.wait();
        let _ = ended.send(Action::Terminal(shell::Msg::Exited(pane)));
    });
    Ok(ShellProcess {
        input,
        killer,
        master: pty.master,
    })
}

fn shell_operation(
    shells: &mut HashMap<shell::PaneId, ShellProcess>,
    actions: &ActionSender,
    operation: shell::Operation,
) -> Option<String> {
    match operation {
        shell::Operation::Spawn {
            pane,
            cwd,
            rows,
            cols,
        } => match open_shell(pane, cwd.as_deref(), pty_size(rows, cols), actions) {
            Ok(process) => {
                shells.insert(pane, process);
                None
            }
            Err(err) => {
                let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane)));
                Some(format!("Could not start a shell: {err}"))
            }
        },
        shell::Operation::Resize { pane, rows, cols } => shells
            .get(&pane)
            .and_then(|shell| shell.master.resize(pty_size(rows, cols)).err())
            .map(|err| format!("Could not resize the shell: {err}")),
        shell::Operation::Write { pane, bytes } => {
            if let Some(shell) = shells.get(&pane) {
                let _ = shell.input.send(bytes);
            }
            None
        }
        shell::Operation::Close(pane) => {
            shells.remove(&pane);
            None
        }
    }
}

fn executable(name: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(path) = std::env::var_os("PATH")
    {
        for dir in std::env::split_paths(&path) {
            for extension in ["exe", "cmd"] {
                let candidate = dir.join(format!("{name}.{extension}"));
                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }
    PathBuf::from(name)
}

async fn version(provider: ProviderId) -> String {
    let name = provider.name().to_ascii_lowercase();
    let binary = executable(&name);
    let mut command = tokio::process::Command::new(&binary);
    command.arg("--version").kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(4), command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            text.lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map_or_else(
                    || format!("{} · Version unavailable", binary.display()),
                    |line| format!("{} · {line}", binary.display()),
                )
        }
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => "Binary not found".into(),
        Err(_) => format!("{} · Version check timed out", binary.display()),
        _ => format!("{} · Version unavailable", binary.display()),
    }
}

fn project_files(cwd: &Path) -> io::Result<Vec<String>> {
    const LIMIT: usize = 4096;
    let git = std::process::Command::new("git")
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(cwd)
        .output();
    let mut paths = if let Ok(output) = git
        && output.status.success()
    {
        output
            .stdout
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
            .filter_map(|path| std::str::from_utf8(path).ok())
            .filter(|path| cwd.join(path).is_file())
            .take(LIMIT)
            .map(str::to_owned)
            .collect()
    } else {
        let mut result = Vec::new();
        let mut dirs = std::collections::VecDeque::from([cwd.to_path_buf()]);
        while let Some(dir) = dirs.pop_front() {
            let entries = if dir == cwd {
                std::fs::read_dir(&dir)?
            } else if let Ok(entries) = std::fs::read_dir(&dir) {
                entries
            } else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() && !entry.file_name().to_string_lossy().starts_with('.') {
                    dirs.push_back(path);
                } else if kind.is_file()
                    && let Some(path) = path.strip_prefix(cwd).ok().and_then(Path::to_str)
                {
                    result.push(path.to_owned());
                }
                if result.len() >= LIMIT {
                    break;
                }
            }
            if result.len() >= LIMIT {
                break;
            }
        }
        result
    };
    paths.sort_unstable();
    paths.dedup();
    Ok(paths)
}

async fn pump_input(actions: ActionSender) {
    let mut events = EventStream::new();
    while let Some(Ok(event)) = events.next().await {
        let action = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => Action::Key(key),
            Event::Mouse(mouse) if mouse.kind != MouseEventKind::Moved => Action::Mouse(mouse),
            Event::Paste(text) => Action::Paste(text),
            Event::Resize(width, height) => Action::Resize(width, height),
            _ => continue,
        };
        if actions.send(action).is_err() {
            break;
        }
    }
}

async fn pump_engine(mut events: mpsc::UnboundedReceiver<EngineEvent>, actions: ActionSender) {
    while let Some(event) = events.recv().await {
        if actions.send(Action::Engine(event)).is_err() {
            break;
        }
    }
}

async fn pump_ticks(actions: ActionSender) {
    let mut interval = tokio::time::interval(TICK);
    loop {
        interval.tick().await;
        if actions.send(Action::Tick(Utc::now())).is_err() {
            break;
        }
    }
}

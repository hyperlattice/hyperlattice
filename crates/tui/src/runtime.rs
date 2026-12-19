use crate::app::{
    self, Action, ActionSender, AppOptions, AppState, Effect, GitAction, OpenCommandContext,
};
use crate::clipboard;
use crate::hosts;
use crate::keymap::Keymap;
use crate::output::BatchBackend;
use crate::paths::Launch;
use crate::paths::Paths;
use crate::prefs::Prefs;
use crate::prompt_history;
use crate::pull_request;
use crate::remote_shell::{RemoteShell, ShellHost, open_remote_shell};
use crate::shell_flow::{IO_CHUNK_BYTES, ShellFlow};
use crate::theme::{ColorDepth, Theme};
use crate::{
    composer, inspector, notices, review, settings, sidebar, terminal as shell, transcript,
};
use chrono::Utc;
use eyre::Result;
use futures_util::StreamExt;
use hl_core::{
    AgentEvent, EngineCommand, EngineEvent, NativeLaunch, Notice, NoticeLevel, ProviderId,
};
use hl_engine::EngineHandle;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use process_wrap::std::ChildWrapper;
use ratatui::Terminal;
use ratatui::crossterm::cursor::Show;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture, Event, EventStream, KeyEventKind,
    KeyboardEnhancementFlags, MouseEventKind, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, SetTitle, disable_raw_mode, enable_raw_mode,
};
use rayon::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, BufRead, Read, Stdout, Write, stdout};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{Instant, timeout};

const TICK: Duration = Duration::from_millis(200);
const SIZE_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const MAX_IMPORT_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DISCOVERY_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BATCH: usize = 512;
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const INLINE_SHELL_TIMEOUT: Duration = Duration::from_secs(30);
const INLINE_SHELL_OUTPUT_LIMIT: usize = 64 * 1024;
const VERIFICATION_SHELL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);
static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);

fn valid_prompt_stash_blob_path(relative: &Path) -> bool {
    !relative.is_absolute()
        && relative.parent() == Some(Path::new("prompt-stash-images"))
        && relative
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn open_external_url(url: &str) -> io::Result<()> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only http:// and https:// URLs can be opened",
        ));
    }
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

fn prompt_stash_blob_digest_matches(relative: &Path, bytes: &[u8]) -> bool {
    relative
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem == composer::hex_digest(bytes))
}

fn write_prompt_stash_blobs(
    blobs: &HashMap<PathBuf, std::sync::Arc<Vec<u8>>>,
    data: &Path,
) -> Result<Vec<PathBuf>, String> {
    let mut persisted = Vec::new();
    for (relative, bytes) in blobs {
        if !valid_prompt_stash_blob_path(relative)
            || !prompt_stash_blob_digest_matches(relative, bytes)
        {
            return Err(format!(
                "Stashed image path {} is not safe",
                relative.display()
            ));
        }
        let path = data.join(relative);
        let existing_matches = std::fs::metadata(&path)
            .map(|metadata| metadata.len() == bytes.len() as u64)
            .unwrap_or(false)
            && std::fs::read(&path)
                .map(|existing| existing.as_slice() == bytes.as_slice())
                .unwrap_or(false);
        if existing_matches {
            persisted.push(relative.clone());
            continue;
        }
        let parent = path
            .parent()
            .ok_or_else(|| "Stashed image path has no parent".to_owned())?;
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        let mut temporary =
            tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
        temporary
            .write_all(bytes)
            .and_then(|()| temporary.as_file().sync_all())
            .map_err(|error| error.to_string())?;
        temporary
            .persist(&path)
            .map_err(|error| error.error.to_string())?;
        persisted.push(relative.clone());
    }
    Ok(persisted)
}

fn read_prompt_stash_image(root: &Path, image: &crate::prefs::StashedImage) -> Option<Vec<u8>> {
    if !valid_prompt_stash_blob_path(&image.file) {
        return None;
    }
    let data = std::fs::read(root.join(&image.file)).ok()?;
    if data.len() as u64 == image.size_bytes && prompt_stash_blob_digest_matches(&image.file, &data)
    {
        Some(data)
    } else {
        None
    }
}

fn prune_prompt_stash_images(prefs: &Prefs, data: &Path) -> Result<(), String> {
    let keep: std::collections::HashSet<PathBuf> = prefs
        .prompt_stash
        .iter()
        .flat_map(|entry| entry.images.iter())
        .map(|image| image.file.clone())
        .collect();
    let directory = data.join("prompt-stash-images");
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            continue;
        }
        let relative = PathBuf::from("prompt-stash-images").join(entry.file_name());
        if !keep.contains(&relative) {
            std::fs::remove_file(entry.path()).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

pub(crate) fn enter_terminal() -> io::Result<Terminal<BatchBackend<Stdout>>> {
    enter_modes()?;
    Terminal::new(BatchBackend::new(stdout()))
}

fn enter_modes() -> io::Result<()> {
    enable_raw_mode()?;
    TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
    execute!(
        stdout(),
        SetTitle("Hyperlattice"),
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        EnableFocusChange
    )?;
    // Querying first can stall startup for two seconds. ANSI terminals can
    // ignore the sequence, while the Windows backend reports Unsupported.
    match execute!(
        stdout(),
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    ) {
        Ok(()) => KEYBOARD_ENHANCED.store(true, Ordering::SeqCst),
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

pub fn restore_terminal() {
    if !TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    if KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst) {
        let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout(), DisableFocusChange);
    let _ = execute!(stdout(), DisableBracketedPaste);
    let _ = execute!(stdout(), DisableMouseCapture);
    let _ = execute!(stdout(), SetTitle("Hyperlattice"));
    let _ = execute!(stdout(), LeaveAlternateScreen);
    let _ = execute!(stdout(), Show);
    let _ = disable_raw_mode();
}

struct TerminalRestore;

impl Drop for TerminalRestore {
    fn drop(&mut self) {
        restore_terminal();
    }
}

pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

pub async fn run(
    engine: EngineHandle,
    paths: Paths,
    live_usage: bool,
    launch: Launch,
    requested_session: Option<String>,
    open_command: OpenCommandContext,
) -> Result<()> {
    let _interrupts = interrupt_guard();
    let prefs_path = paths.prefs();
    let mut prefs = Prefs::load(&prefs_path);
    if live_usage && !prefs_path.exists() {
        prefs.sidebar_open = true;
    }
    let save_prompt_history = prefs.save_prompt_history;
    let (keymap, keymap_warnings) = Keymap::load(&paths.keybindings());
    let (theme, theme_warnings) = Theme::load(&paths.config, prefs.theme.as_deref());
    let color_depth = terminal_color_depth();
    let (actions, mut inbox) = mpsc::unbounded_channel::<Action>();
    let _restore = TerminalRestore;
    let mut terminal = enter_terminal()?;
    let size = terminal.size()?;
    let mut state = AppState::new(AppOptions {
        theme: theme.for_terminal(color_depth),
        themes: Theme::available(&paths.config),
        keymap,
        prefs,
        size: (size.width, size.height),
        now: Utc::now(),
        actions: actions.clone(),
        requested_session,
        open_command,
    });
    state.model.local_device_name = hl_mux::server::default_node_name();
    for text in keymap_warnings.into_iter().chain(theme_warnings) {
        let _ = actions.send(Action::Notify(Notice {
            level: NoticeLevel::Warning,
            text,
        }));
    }
    if let Launch::Home {
        rejected: Some(rejected),
        home,
    } = &launch
    {
        let _ = actions.send(Action::Notify(Notice {
            level: NoticeLevel::Warning,
            text: format!(
                "Hyperlattice was started in {}, a system folder. It opened {} instead",
                rejected.display(),
                home.as_deref()
                    .map_or_else(|| "no folder".into(), crate::paths::display)
            ),
        }));
    }

    if save_prompt_history {
        load_prompt_history(paths.prompt_history(), actions.clone());
    }
    tokio::spawn(pump_engine(engine.events, actions.clone()));
    tokio::spawn(pump_ticks(actions.clone()));

    let (input, input_control) = mpsc::unbounded_channel();
    let app = event_loop(
        &mut terminal,
        &mut state,
        &mut inbox,
        Channels {
            actions: &actions,
            engine: &engine.commands,
            input: &input,
        },
        &paths,
        color_depth,
    );
    tokio::select! {
        result = app => result,
        result = pump_input(actions.clone(), input_control) => Ok(result?),
    }
}

fn load_prompt_history(path: PathBuf, actions: ActionSender) {
    tokio::task::spawn_blocking(move || {
        let entries = prompt_history::load(&path);
        if !entries.is_empty() {
            let _ = actions.send(Action::Composer(composer::Msg::PromptHistoryLoaded(
                entries,
            )));
        }
    });
}

#[cfg(windows)]
fn interrupt_guard() -> Option<tokio::signal::windows::CtrlC> {
    tokio::signal::windows::ctrl_c().ok()
}

#[cfg(unix)]
fn interrupt_guard() -> Option<tokio::signal::unix::Signal> {
    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok()
}

fn terminal_color_depth() -> ColorDepth {
    let var = |name| std::env::var(name).ok();
    ColorDepth::detect(
        var("COLORTERM").as_deref(),
        var("TERM").as_deref(),
        std::env::var_os("WT_SESSION").is_some_and(|value| !value.is_empty()),
        cfg!(windows),
    )
}

struct Channels<'a> {
    actions: &'a ActionSender,
    engine: &'a mpsc::UnboundedSender<EngineCommand>,
    input: &'a mpsc::UnboundedSender<InputControl>,
}

fn tick_needs_redraw(state: &AppState, now: chrono::DateTime<Utc>) -> bool {
    if notices::has_visible(&state.notices) {
        return true;
    }
    if now.timestamp() / 60 != state.model.now.timestamp() / 60 {
        return true;
    }
    let soon = now + chrono::Duration::milliseconds(TICK.as_millis() as i64);
    if sidebar::earliest_snooze_deadline(&state.sidebar).is_some_and(|deadline| deadline <= soon) {
        return true;
    }
    let frame = |at: chrono::DateTime<Utc>| {
        at.timestamp_millis()
            .div_euclid(transcript::THINKING_FRAME_MS)
    };
    state
        .model
        .status
        .values()
        .any(|status| *status == hl_core::SessionStatus::Running)
        && frame(now) != frame(state.model.now)
}

fn apply_action(state: &mut AppState, action: Action, effects: &mut Vec<Effect>) -> bool {
    let needed = needs_redraw(state, &action);
    if needed || !matches!(action, Action::Tick(_)) {
        effects.extend(app::update(state, action));
    } else if let Action::Tick(now) = action {
        state.model.now = now;
    }
    needed
}

fn write_large_paste(data_dir: &Path, text: &str) -> io::Result<PathBuf> {
    let root = data_dir.join("pasted-text");
    std::fs::create_dir_all(&root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    }
    let name = format!(
        "paste-{}-{}.txt",
        Utc::now().format("%Y%m%d%H%M%S"),
        uuid::Uuid::new_v4().simple()
    );
    let path = root.join(name);
    let mut file = tempfile::NamedTempFile::new_in(&root)?;
    file.write_all(text.as_bytes())?;
    file.persist(&path).map_err(|error| error.error)?;
    Ok(path)
}

pub fn prepare_large_paste(
    state: &AppState,
    action: Action,
    paths: &Paths,
    actions: &ActionSender,
) -> Action {
    if let Action::InlineClipboard(clip) = action {
        return match clip {
            clipboard::Clip::Text(text) => Action::Paste(text),
            clipboard::Clip::Image(attachment) => {
                Action::Clipboard(clipboard::Clip::Image(attachment))
            }
        };
    }
    let (text, inline_action) = match action {
        Action::Paste(text) => (text, false),
        Action::Clipboard(clipboard::Clip::Text(text)) => (text, true),
        other => return other,
    };
    if text.len() < composer::LARGE_PASTE_BYTES || !app::paste_targets_composer(state) {
        return if inline_action {
            Action::Clipboard(clipboard::Clip::Text(text))
        } else {
            Action::Paste(text)
        };
    }
    match write_large_paste(&paths.data, &text) {
        Ok(path) => Action::Composer(composer::Msg::LargePaste {
            path,
            bytes: text.len(),
        }),
        Err(error) => {
            let _ = actions.send(Action::Notify(Notice {
                level: NoticeLevel::Warning,
                text: format!(
                    "Could not attach the large paste, so it was inserted inline: {error}"
                ),
            }));
            Action::PasteInline(text)
        }
    }
}

fn input_driven(action: &Action) -> bool {
    matches!(
        action,
        Action::Key(_) | Action::Mouse(_) | Action::Paste(_) | Action::PasteInline(_)
    )
}

/// Small terminal writes are almost always echo or prompt updates that
/// follow a keystroke; rendering them immediately instead of waiting for
/// the next frame interval measurably lowers input latency. Large writes
/// (flood output, full-screen repaints) stay frame-capped so bulk output
/// cannot starve the loop with render work.
fn echo_driven(action: &Action) -> bool {
    const ECHO_BYTES: usize = 256;
    matches!(
        action,
        Action::Terminal(shell::Msg::Output { len, .. }) if *len <= ECHO_BYTES
    )
}

fn needs_redraw(state: &AppState, action: &Action) -> bool {
    match action {
        Action::Tick(now) => tick_needs_redraw(state, *now),
        // Pure motion only matters as input to a shell that requested it. Any
        // visible response arrives as shell output, so motion itself must not
        // invalidate every frame while the pointer moves.
        Action::Mouse(mouse) => mouse.kind != MouseEventKind::Moved,
        _ => true,
    }
}

async fn event_loop(
    terminal: &mut Terminal<BatchBackend<Stdout>>,
    state: &mut AppState,
    inbox: &mut mpsc::UnboundedReceiver<Action>,
    channels: Channels<'_>,
    paths: &Paths,
    color_depth: ColorDepth,
) -> Result<()> {
    let Channels {
        actions,
        engine,
        input,
    } = channels;
    let refresh_paths = paths.clone();
    let refresh_actions = actions.clone();
    tokio::spawn(async move {
        loop {
            let _ = crate::hosts::refresh_topology_caches(&refresh_paths).await;
            let saved_hosts = crate::hosts::load(&refresh_paths).unwrap_or_default();
            if let Ok(reports) = crate::hosts::read_host_session_cache(&refresh_paths) {
                let now = Utc::now();
                let mut choices = Vec::new();
                let mut machines = Vec::new();
                for report in reports {
                    let age_seconds = report
                        .probed_at
                        .map(|probed_at| (now - probed_at).num_seconds().max(0) as u64);
                    let total_panes: usize = report.sessions.iter().map(|s| s.panes).sum();
                    let status = if report.online {
                        shell::overlays::MachineStatus::Online
                    } else if let Some(err) = &report.error {
                        let lower = err.to_ascii_lowercase();
                        if lower.contains("auth")
                            || lower.contains("permission denied")
                            || lower.contains("host key")
                            || lower.contains("unauthorized")
                        {
                            shell::overlays::MachineStatus::AuthError
                        } else {
                            shell::overlays::MachineStatus::Error(err.clone())
                        }
                    } else {
                        shell::overlays::MachineStatus::Offline
                    };
                    let tailscale = saved_hosts.get(&report.name).is_some_and(|h| h.tailscale);
                    let tags = report
                        .node
                        .as_ref()
                        .map(|n| n.tags.clone())
                        .unwrap_or_default();
                    machines.push(shell::overlays::RemoteMachineInfo {
                        name: report.name.clone(),
                        endpoint: report.endpoint.clone(),
                        status,
                        latency_ms: report.rtt_ms.map(|ms| ms.round() as u32),
                        sessions: report.sessions.len(),
                        panes: total_panes,
                        tags,
                        tailscale,
                        last_error: report.error.clone(),
                    });
                    for session in report.sessions {
                        let session_id = session.id.to_string();
                        choices.push(shell::RemoteSessionChoice {
                            host: report.name.clone(),
                            session: session_id.clone(),
                            pane: None,
                            label: session.label.clone(),
                            panes: session.panes,
                            age_seconds,
                            online: report.online,
                        });
                        if session.panes > 1 {
                            for pane in session.pane_ids {
                                choices.push(shell::RemoteSessionChoice {
                                    host: report.name.clone(),
                                    session: session_id.clone(),
                                    pane: Some(pane.to_string()),
                                    label: session.label.clone(),
                                    panes: session.panes,
                                    age_seconds,
                                    online: report.online,
                                });
                            }
                        }
                    }
                }
                let _ =
                    refresh_actions.send(Action::Terminal(shell::Msg::RemoteMachines(machines)));
                let _ = refresh_actions.send(Action::Terminal(shell::Msg::RemoteSessions(choices)));
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    });
    let mut shells = HashMap::<shell::PaneId, ShellProcess>::new();
    let mut pull_request_watches = pull_request::Watches::default();
    if !direct_local_shell() {
        // Warm the local mux daemon in the background so the first shell
        // pane opens without waiting for server autostart.
        let root = paths.data.join("mux");
        tokio::spawn(async move {
            let _ = hl_mux::client::MuxClient::connect_root(&root, true).await;
        });
    }
    let mut pending_restore = read_shell_layout(paths);
    let mut layout_persister =
        ShellLayoutPersister::new(pending_restore.as_ref().map(|saved| saved.bytes.clone()));
    let mut redraw = true;
    let mut last_title = "Hyperlattice".to_owned();
    let mut last_draw = None::<Instant>;
    let mut pending = VecDeque::new();
    let mut immediate_redraw = false;
    let mut immediate_echo = false;
    let mut last_echo_draw = None::<Instant>;
    let mut last_size_check = Instant::now();
    loop {
        let mut effects = if last_size_check.elapsed() >= SIZE_CHECK_INTERVAL {
            last_size_check = Instant::now();
            let size = terminal.size()?;
            if (size.width, size.height) != state.size {
                redraw = true;
                app::update(state, Action::Resize(size.width, size.height))
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        // Echo-driven redraws skip the frame cap, but not each other:
        // bursts of small writes (spinners, progress bars) coalesce to one
        // immediate draw per 4ms and otherwise fall back to the frame cap.
        if immediate_echo
            && last_echo_draw.is_some_and(|at| at.elapsed() < Duration::from_millis(4))
        {
            immediate_echo = false;
        }
        let skip_frame_cap = immediate_redraw || immediate_echo;
        let mut draw_now = redraw;
        if redraw
            && !skip_frame_cap
            && let Some(wait) = last_draw.and_then(|at| FRAME_INTERVAL.checked_sub(at.elapsed()))
        {
            if pending.is_empty() {
                match timeout(wait, inbox.recv()).await {
                    Ok(Some(action)) => pending.push_back(action),
                    Ok(None) => {
                        if pending_restore.is_none() {
                            layout_persister.flush_sync(paths, state).await;
                        }
                        return Ok(());
                    }
                    Err(_) => {}
                }
            }
            if !pending.is_empty() {
                draw_now = false;
            }
        }
        let echo_draw = immediate_echo;
        immediate_redraw = false;
        immediate_echo = false;
        if draw_now {
            if echo_draw {
                last_echo_draw = Some(Instant::now());
            }
            last_draw = Some(Instant::now());
            let title = app::window_title(state);
            if title != last_title {
                execute!(stdout(), SetTitle(title.as_str()))?;
                last_title = title;
            }
            terminal.draw(|frame| app::view(state, frame))?;
            redraw = false;
        }

        let action = if let Some(action) = pending.pop_front() {
            action
        } else {
            let Some(action) = inbox.recv().await else {
                if pending_restore.is_none() {
                    layout_persister.flush_sync(paths, state).await;
                }
                return Ok(());
            };
            action
        };
        let mut layout_urgent = false;
        let prev_terminal_focus = state.focus == crate::app::Focus::Terminal;
        let input_action = input_driven(&action);
        let echo_action = echo_driven(&action);
        layout_urgent |= is_urgent_layout_action(&action);
        retire_shell_action(&mut shells, &action);
        let action = prepare_large_paste(state, action, paths, actions);
        let needed = apply_action(state, action, &mut effects);
        redraw |= needed;
        immediate_redraw |= needed && input_action;
        immediate_echo |= needed && echo_action;
        for _ in 0..MAX_BATCH {
            match pending.pop_front().or_else(|| inbox.try_recv().ok()) {
                Some(action) => {
                    let input_action = input_driven(&action);
                    let echo_action = echo_driven(&action);
                    layout_urgent |= is_urgent_layout_action(&action);
                    retire_shell_action(&mut shells, &action);
                    let action = prepare_large_paste(state, action, paths, actions);
                    let needed = apply_action(state, action, &mut effects);
                    redraw |= needed;
                    immediate_redraw |= needed && input_action;
                    immediate_echo |= needed && echo_action;
                }
                None => break,
            }
        }
        layout_urgent |= (state.focus == crate::app::Focus::Terminal) != prev_terminal_focus;
        let layout_ready = prepare_shell_restore(state, &mut pending_restore, &mut pending);
        if layout_ready {
            layout_persister.maybe_persist(paths, state, layout_urgent);
        }
        for effect in effects {
            let failure = match effect {
                Effect::Alert => io::stdout()
                    .write_all(attention_alert_bytes())
                    .and_then(|()| io::stdout().flush())
                    .err()
                    .map(|error| error.to_string()),
                Effect::Quit => {
                    if layout_ready {
                        layout_persister.flush_sync(paths, state).await;
                    }
                    let _ = engine.send(EngineCommand::Shutdown);
                    return Ok(());
                }
                Effect::Engine(command) => {
                    let _ = engine.send(command);
                    None
                }
                Effect::CreateScratchSession { account } => {
                    let scratch = paths.data.join("scratch");
                    let id = uuid::Uuid::new_v4().simple().to_string();
                    let name = format!("{}-{}", Utc::now().format("%Y%m%d-%H%M%S"), &id[..8]);
                    let cwd = scratch.join(name);
                    match std::fs::create_dir_all(&cwd) {
                        Ok(()) => {
                            let project = hl_engine::history::project_id(&scratch);
                            let _ = engine.send(EngineCommand::AddProject {
                                root: scratch.clone(),
                            });
                            let _ = engine.send(EngineCommand::CreateSessionIn {
                                account,
                                project,
                                cwd,
                            });
                            None
                        }
                        Err(error) => Some(format!(
                            "Could not create scratch folder {}: {error}",
                            cwd.display()
                        )),
                    }
                }
                Effect::Launch(launch) => {
                    let result = hand_off(terminal, input, &launch).await;
                    last_title = "Hyperlattice".to_owned();
                    let _ = engine.send(EngineCommand::LaunchEnded {
                        id: launch.id,
                        success: matches!(result, Ok(true)),
                    });
                    result.err()
                }
                Effect::Terminal(operation) => {
                    shell_operation(&mut shells, actions, paths, operation)
                }
                Effect::OpenUrl(url) => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let result = open_external_url(&url);
                        if let Err(error) = result {
                            let _ = actions.send(Action::Notify(Notice {
                                level: NoticeLevel::Warning,
                                text: format!("Could not open link {url}: {error}"),
                            }));
                        }
                    });
                    None
                }
                Effect::AddRemoteHost {
                    name,
                    endpoint,
                    tailscale,
                } => {
                    let paths = paths.clone();
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let result =
                            crate::hosts::add_host(&paths, name.clone(), endpoint, tailscale);
                        match result {
                            Ok(()) => {
                                let _ = actions.send(Action::Notify(Notice {
                                    level: NoticeLevel::Success,
                                    text: format!("Saved remote machine {name}. Probing…"),
                                }));
                                let _ = actions.send(Action::Effect(Effect::RefreshRemoteHosts));
                            }
                            Err(error) => {
                                let _ = actions.send(Action::Notify(Notice {
                                    level: NoticeLevel::Error,
                                    text: format!("Could not add machine {name}: {error}"),
                                }));
                            }
                        }
                    });
                    None
                }
                Effect::RemoveRemoteHost(name) => {
                    let paths = paths.clone();
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let result = crate::hosts::remove_host(&paths, &name);
                        match result {
                            Ok(()) => {
                                let _ = actions.send(Action::Notify(Notice {
                                    level: NoticeLevel::Info,
                                    text: format!("Removed remote machine {name}."),
                                }));
                                let _ = actions.send(Action::Effect(Effect::RefreshRemoteHosts));
                            }
                            Err(error) => {
                                let _ = actions.send(Action::Notify(Notice {
                                    level: NoticeLevel::Error,
                                    text: format!("Could not remove machine {name}: {error}"),
                                }));
                            }
                        }
                    });
                    None
                }
                Effect::RefreshRemoteHosts => {
                    let refresh_paths = paths.clone();
                    let refresh_actions = actions.clone();
                    tokio::spawn(async move {
                        let _ = crate::hosts::refresh_topology_caches(&refresh_paths).await;
                        let saved_hosts = crate::hosts::load(&refresh_paths).unwrap_or_default();
                        if let Ok(reports) = crate::hosts::read_host_session_cache(&refresh_paths) {
                            let now = Utc::now();
                            let mut choices = Vec::new();
                            let mut machines = Vec::new();
                            for report in reports {
                                let age_seconds = report
                                    .probed_at
                                    .map(|probed_at| (now - probed_at).num_seconds().max(0) as u64);
                                let total_panes: usize =
                                    report.sessions.iter().map(|s| s.panes).sum();
                                let status = if report.online {
                                    shell::overlays::MachineStatus::Online
                                } else if let Some(err) = &report.error {
                                    let lower = err.to_ascii_lowercase();
                                    if lower.contains("auth")
                                        || lower.contains("permission denied")
                                        || lower.contains("host key")
                                        || lower.contains("unauthorized")
                                    {
                                        shell::overlays::MachineStatus::AuthError
                                    } else {
                                        shell::overlays::MachineStatus::Error(err.clone())
                                    }
                                } else {
                                    shell::overlays::MachineStatus::Offline
                                };
                                let tailscale =
                                    saved_hosts.get(&report.name).is_some_and(|h| h.tailscale);
                                let tags = report
                                    .node
                                    .as_ref()
                                    .map(|n| n.tags.clone())
                                    .unwrap_or_default();
                                machines.push(shell::overlays::RemoteMachineInfo {
                                    name: report.name.clone(),
                                    endpoint: report.endpoint.clone(),
                                    status,
                                    latency_ms: report.rtt_ms.map(|ms| ms.round() as u32),
                                    sessions: report.sessions.len(),
                                    panes: total_panes,
                                    tags,
                                    tailscale,
                                    last_error: report.error.clone(),
                                });
                                for session in report.sessions {
                                    let session_id = session.id.to_string();
                                    choices.push(shell::RemoteSessionChoice {
                                        host: report.name.clone(),
                                        session: session_id.clone(),
                                        pane: None,
                                        label: session.label.clone(),
                                        panes: session.panes,
                                        age_seconds,
                                        online: report.online,
                                    });
                                }
                            }
                            let _ = refresh_actions
                                .send(Action::Terminal(shell::Msg::RemoteMachines(machines)));
                            let _ = refresh_actions
                                .send(Action::Terminal(shell::Msg::RemoteSessions(choices)));
                        }
                    });
                    None
                }
                Effect::Review(request) => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let result = git_review(&request);
                        let _ =
                            actions.send(Action::Review(review::Msg::Loaded(request.id, result)));
                    });
                    None
                }
                Effect::LoadInspector(request) => {
                    let actions = actions.clone();
                    let config_dir = paths.config.clone();
                    let data_dir = paths.data.clone();
                    tokio::task::spawn_blocking(move || {
                        let reply = load_inspector(&request, &config_dir, &data_dir);
                        let _ = actions
                            .send(Action::Inspector(inspector::Msg::Loaded(request.id, reply)));
                    });
                    None
                }
                Effect::RunInTerminal { .. } => None,
                Effect::RunShellCommand {
                    session,
                    cwd,
                    command,
                    local_only,
                } => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let (output, exit_code) = run_inline_shell(&cwd, &command);
                        let _ = actions.send(Action::ShellCompleted {
                            session,
                            command,
                            output,
                            exit_code,
                            local_only,
                            verification: false,
                        });
                    });
                    None
                }
                Effect::RunVerification {
                    session,
                    cwd,
                    automatic,
                } => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let script = discover_scripts(Some(&cwd))
                            .into_iter()
                            .find(|script| script.name == "verify");
                        if let Some(script) = script {
                            let timeout = script
                                .timeout_secs
                                .map(Duration::from_secs)
                                .unwrap_or(VERIFICATION_SHELL_TIMEOUT);
                            let command = script.command;
                            let (output, exit_code) =
                                run_inline_shell_bounded(&cwd, &command, timeout);
                            let _ = actions.send(Action::ShellCompleted {
                                session,
                                command,
                                output,
                                exit_code,
                                local_only: false,
                                verification: true,
                            });
                        } else if !automatic {
                            let _ = actions.send(Action::Command(crate::commands::Command::new(
                                "inspector.scripts",
                            )));
                        }
                    });
                    None
                }
                Effect::EditInExternalEditor { initial } => {
                    let result = edit_in_external_editor(terminal, input, &initial).await;
                    last_title = "Hyperlattice".to_owned();
                    match result {
                        Ok(Some(text)) => {
                            let _ =
                                actions.send(Action::Composer(composer::Msg::ExternalEdited(text)));
                            None
                        }
                        Ok(None) => None,
                        Err(error) => Some(error),
                    }
                }
                Effect::ExportTranscript { path, content } => {
                    match std::fs::write(&path, content) {
                        Ok(()) => {
                            let _ = actions.send(Action::Notify(Notice {
                                level: NoticeLevel::Success,
                                text: format!("Exported transcript to {}", path.display()),
                            }));
                            None
                        }
                        Err(error) => Some(format!("Could not export transcript: {error}")),
                    }
                }
                Effect::CreateHandoff {
                    session,
                    node,
                    cwd,
                    title,
                    provider,
                    native_id,
                } => {
                    let transcript_dir = paths.data.join("handoffs/transcripts");
                    let transcript_path = transcript_dir.join(format!(
                        "outgoing-{}-{}.jsonl",
                        session,
                        uuid::Uuid::new_v4().simple()
                    ));
                    let prepared = std::fs::create_dir_all(&transcript_dir).and_then(|()| {
                        let file = std::fs::File::create(&transcript_path)?;
                        let transcript =
                            state.model.transcripts.get(&session).ok_or_else(|| {
                                io::Error::new(io::ErrorKind::NotFound, "transcript is not loaded")
                            })?;
                        transcript.write_jsonl_with_cwd(
                            std::io::BufWriter::new(file),
                            &title,
                            Some(cwd.as_path()),
                        )
                    });
                    if let Err(error) = prepared {
                        let _ = actions.send(Action::Notify(Notice {
                            level: NoticeLevel::Error,
                            text: format!("Could not prepare handoff transcript: {error}"),
                        }));
                        None
                    } else {
                        let _ = actions.send(Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: format!("Creating handoff package for {node}…"),
                        }));
                        let actions = actions.clone();
                        let paths = paths.clone();
                        tokio::task::spawn_blocking(move || {
                            run_handoff_effect(HandoffEffectRequest {
                                session,
                                node,
                                cwd,
                                title,
                                provider,
                                native_id,
                                transcript_path,
                                paths,
                                actions,
                            });
                        });
                        None
                    }
                }
                Effect::ImportSessionFile(path) => {
                    match read_import_file(&path, MAX_IMPORT_FILE_BYTES) {
                        Ok(content) => {
                            let (title, exported_cwd, events) =
                                crate::transcript::Transcript::from_jsonl(&content);
                            if events.is_empty() {
                                Some(format!("No session messages found in {}.", path.display()))
                            } else {
                                let title = title.unwrap_or_else(|| {
                                    path.file_stem()
                                        .map(|s| s.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| "Imported session".into())
                                });
                                let cwd = exported_cwd
                                    .filter(|p| p.is_dir())
                                    .or_else(|| {
                                        path.parent().filter(|p| p.is_dir()).map(Path::to_path_buf)
                                    })
                                    .or_else(|| std::env::current_dir().ok())
                                    .unwrap_or_else(|| PathBuf::from("."));
                                let _ = actions.send(Action::SessionImported {
                                    title,
                                    cwd,
                                    events,
                                    provider: None,
                                    native_id: None,
                                    archive_source: None,
                                });
                                None
                            }
                        }
                        Err(error) => Some(format!("Could not read {}: {error}", path.display())),
                    }
                }
                Effect::ReloadConfig => {
                    let prefs = Prefs::load(&paths.prefs());
                    let (keymap, keymap_warnings) = Keymap::load(&paths.keybindings());
                    let (theme, theme_warnings) =
                        Theme::load(&paths.config, prefs.theme.as_deref());
                    let themes = Theme::available(&paths.config);
                    let _ = actions.send(Action::ConfigReloaded {
                        keymap,
                        theme: theme.for_terminal(color_depth),
                        themes,
                        prefs: Box::new(prefs),
                    });
                    keymap_warnings
                        .into_iter()
                        .chain(theme_warnings)
                        .reduce(|all, next| format!("{all} {next}"))
                }
                Effect::SaveKeybinding {
                    key,
                    command,
                    arg,
                    when,
                } => save_keybinding(
                    &paths.keybindings(),
                    &key,
                    &command,
                    arg.as_deref(),
                    when.as_deref(),
                )
                .err(),
                Effect::Git(git_action) => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        run_git_action(git_action, &actions);
                    });
                    None
                }
                Effect::PullRequestStatus { session, cwd } => {
                    let actions = actions.clone();
                    let watching = pull_request_watches.is_watching_dir(session, &cwd);
                    tokio::spawn(async move {
                        let lookup = pull_request::Client::new(executable("gh"))
                            .lookup(&cwd)
                            .await;
                        let _ =
                            actions.send(match pull_request::status_view(lookup, watching, cwd) {
                                Ok(spec) => Action::OpenPicker(spec),
                                Err(notice) => Action::Notify(notice),
                            });
                    });
                    None
                }
                Effect::PreparePullRequestReview { session, cwd } => {
                    let actions = actions.clone();
                    tokio::spawn(async move {
                        let lookup = pull_request::Client::new(executable("gh"))
                            .lookup(&cwd)
                            .await;
                        let action = match lookup {
                            pull_request::Lookup::Found(pull_request)
                                if pull_request.state != "OPEN" =>
                            {
                                Action::Notify(Notice {
                                    level: NoticeLevel::Info,
                                    text: format!(
                                        "PR #{} is {}; only an open pull request can be reviewed.",
                                        pull_request.number,
                                        pull_request.state_label()
                                    ),
                                })
                            }
                            pull_request::Lookup::Found(pull_request) => {
                                match pull_request::review_view(&pull_request, session, cwd) {
                                    Ok(spec) => Action::OpenPicker(spec),
                                    Err(notice) => Action::Notify(notice),
                                }
                            }
                            pull_request::Lookup::Missing { branch } => Action::Notify(Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "No pull request is linked to branch {branch}; create one first."
                                ),
                            }),
                            pull_request::Lookup::Unavailable(problem) => Action::Notify(Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "Could not inspect the pull request: {}",
                                    problem.message()
                                ),
                            }),
                        };
                        let _ = actions.send(action);
                    });
                    None
                }
                Effect::ApprovePullRequest { cwd, .. } => {
                    let actions = actions.clone();
                    tokio::spawn(async move {
                        let client = pull_request::Client::new(executable("gh"));
                        let notice = match client.lookup(&cwd).await {
                            pull_request::Lookup::Found(pull_request)
                                if pull_request.state != "OPEN" =>
                            {
                                Notice {
                                    level: NoticeLevel::Info,
                                    text: format!(
                                        "PR #{} is {}; only an open pull request can be approved.",
                                        pull_request.number,
                                        pull_request.state_label()
                                    ),
                                }
                            }
                            pull_request::Lookup::Found(pull_request) => {
                                match client.viewer_login(&cwd, &pull_request.url).await {
                                    Ok(login) => {
                                        match client
                                            .approved_at_head(&cwd, &pull_request, &login)
                                            .await
                                        {
                                            Ok(true) => Notice {
                                                level: NoticeLevel::Info,
                                                text: format!(
                                                    "You already approved PR #{}.",
                                                    pull_request.number
                                                ),
                                            },
                                            Ok(false) => {
                                                match client.approve(&cwd, &pull_request).await {
                                                    Ok(()) => Notice {
                                                        level: NoticeLevel::Success,
                                                        text: format!(
                                                            "Approved PR #{}.",
                                                            pull_request.number
                                                        ),
                                                    },
                                                    Err(problem) => Notice {
                                                        level: NoticeLevel::Warning,
                                                        text: format!(
                                                            "Could not approve PR #{}: {}",
                                                            pull_request.number,
                                                            problem.message()
                                                        ),
                                                    },
                                                }
                                            }
                                            Err(problem) => Notice {
                                                level: NoticeLevel::Warning,
                                                text: format!(
                                                    "Could not inspect pull request reviews: {}",
                                                    problem.message()
                                                ),
                                            },
                                        }
                                    }
                                    Err(problem) => Notice {
                                        level: NoticeLevel::Warning,
                                        text: format!(
                                            "Could not determine the signed-in reviewer: {}",
                                            problem.message()
                                        ),
                                    },
                                }
                            }
                            pull_request::Lookup::Missing { branch } => Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "No pull request is linked to branch {branch}; create one first."
                                ),
                            },
                            pull_request::Lookup::Unavailable(problem) => Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "Could not inspect the pull request: {}",
                                    problem.message()
                                ),
                            },
                        };
                        let _ = actions.send(Action::Notify(notice));
                    });
                    None
                }
                Effect::PreparePullRequestMerge { session, cwd } => {
                    let actions = actions.clone();
                    tokio::spawn(async move {
                        let client = pull_request::Client::new(executable("gh"));
                        let action = match client.lookup(&cwd).await {
                            pull_request::Lookup::Found(pull_request) => {
                                if let Some(text) = pull_request::merge_blocker(&pull_request) {
                                    Action::Notify(Notice {
                                        level: NoticeLevel::Warning,
                                        text,
                                    })
                                } else {
                                    match pull_request::merge_view(&pull_request, session, cwd) {
                                        Ok(spec) => Action::OpenPicker(spec),
                                        Err(notice) => Action::Notify(notice),
                                    }
                                }
                            }
                            pull_request::Lookup::Missing { branch } => Action::Notify(Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "No pull request is linked to branch {branch}; create one first."
                                ),
                            }),
                            pull_request::Lookup::Unavailable(problem) => Action::Notify(Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "Could not inspect the pull request: {}",
                                    problem.message()
                                ),
                            }),
                        };
                        let _ = actions.send(action);
                    });
                    None
                }
                Effect::MergePullRequest {
                    session,
                    cwd,
                    number,
                    head,
                    method,
                } => {
                    let Some(method) = pull_request::MergeMethod::parse(&method) else {
                        let _ = actions.send(Action::Notify(Notice {
                            level: NoticeLevel::Warning,
                            text: "Unknown pull request merge method.".into(),
                        }));
                        continue;
                    };
                    let actions = actions.clone();
                    tokio::spawn(async move {
                        let client = pull_request::Client::new(executable("gh"));
                        let notice = match client.lookup(&cwd).await {
                            pull_request::Lookup::Found(pull_request) => {
                                if let Some(text) = pull_request::merge_blocker(&pull_request) {
                                    Notice {
                                        level: NoticeLevel::Warning,
                                        text,
                                    }
                                } else if let Some(text) = pull_request::merge_identity_blocker(
                                    &pull_request,
                                    number,
                                    &head,
                                ) {
                                    Notice {
                                        level: NoticeLevel::Warning,
                                        text,
                                    }
                                } else {
                                    match client.merge(&cwd, &pull_request, method).await {
                                        Ok(pull_request::MergeOutcome::Merged) => {
                                            let _ = actions.send(Action::Effect(
                                                Effect::StopPullRequestWatch {
                                                    session,
                                                    reason: None,
                                                },
                                            ));
                                            Notice {
                                                level: NoticeLevel::Success,
                                                text: format!(
                                                    "Merged PR #{} using {}.",
                                                    pull_request.number,
                                                    method.label()
                                                ),
                                            }
                                        }
                                        Ok(pull_request::MergeOutcome::MergeQueue) => Notice {
                                            level: NoticeLevel::Info,
                                            text: format!(
                                                "GitHub accepted PR #{} for the merge queue; the queue controls the merge method.",
                                                pull_request.number
                                            ),
                                        },
                                        Err(problem) => Notice {
                                            level: NoticeLevel::Warning,
                                            text: format!(
                                                "Could not merge PR #{}: {}",
                                                pull_request.number,
                                                problem.message()
                                            ),
                                        },
                                    }
                                }
                            }
                            pull_request::Lookup::Missing { branch } => Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "No pull request is linked to branch {branch}; create one first."
                                ),
                            },
                            pull_request::Lookup::Unavailable(problem) => Notice {
                                level: NoticeLevel::Warning,
                                text: format!(
                                    "Could not inspect the pull request: {}",
                                    problem.message()
                                ),
                            },
                        };
                        let _ = actions.send(Action::Notify(notice));
                    });
                    None
                }
                Effect::ReviewPullRequest {
                    cwd,
                    number,
                    head,
                    verdict,
                    body,
                    ..
                } => {
                    let actions = actions.clone();
                    tokio::spawn(async move {
                        let client = pull_request::Client::new(executable("gh"));
                        let notice = match pull_request::ReviewVerdict::parse(&verdict) {
                            None => Notice {
                                level: NoticeLevel::Warning,
                                text: format!("Unknown pull request review verdict {verdict:?}."),
                            },
                            Some(verdict) => match client.lookup(&cwd).await {
                                pull_request::Lookup::Found(pull_request)
                                    if pull_request.state != "OPEN" =>
                                {
                                    Notice {
                                        level: NoticeLevel::Info,
                                        text: format!(
                                            "PR #{} is {}; only an open pull request can be reviewed.",
                                            pull_request.number,
                                            pull_request.state_label()
                                        ),
                                    }
                                }
                                pull_request::Lookup::Found(pull_request) => {
                                    if let Some(text) = pull_request::review_identity_blocker(
                                        &pull_request,
                                        number,
                                        &head,
                                    ) {
                                        Notice {
                                            level: NoticeLevel::Warning,
                                            text,
                                        }
                                    } else {
                                        match client
                                            .review(&cwd, &pull_request, verdict, &body)
                                            .await
                                        {
                                            Ok(()) => Notice {
                                                level: NoticeLevel::Success,
                                                text: format!(
                                                    "{} PR #{}.",
                                                    verdict.success(),
                                                    pull_request.number
                                                ),
                                            },
                                            Err(problem) => Notice {
                                                level: NoticeLevel::Warning,
                                                text: format!(
                                                    "Could not submit a review on PR #{}: {}",
                                                    pull_request.number,
                                                    problem.message()
                                                ),
                                            },
                                        }
                                    }
                                }
                                pull_request::Lookup::Missing { branch } => Notice {
                                    level: NoticeLevel::Warning,
                                    text: format!(
                                        "No pull request is linked to branch {branch}; create one first."
                                    ),
                                },
                                pull_request::Lookup::Unavailable(problem) => Notice {
                                    level: NoticeLevel::Warning,
                                    text: format!(
                                        "Could not inspect the pull request: {}",
                                        problem.message()
                                    ),
                                },
                            },
                        };
                        let _ = actions.send(Action::Notify(notice));
                    });
                    None
                }
                Effect::WatchPullRequest {
                    session,
                    cwd,
                    enable,
                } => {
                    let watching = pull_request_watches.is_watching(session);
                    let current = pull_request_watches.is_watching_dir(session, &cwd);
                    let text = match enable.unwrap_or(!watching) {
                        true if current => "Already watching this chat's pull request.",
                        true => {
                            let notify_actions = actions.clone();
                            pull_request_watches.start(
                                session,
                                cwd,
                                pull_request::Client::new(executable("gh")),
                                pull_request::WATCH_INTERVAL,
                                move |notice| {
                                    let _ = notify_actions.send(Action::Notify(notice));
                                },
                            );
                            "Watching the pull request every 2 minutes; /pr-watch off stops."
                        }
                        false if pull_request_watches.stop(session) => {
                            "Stopped watching the pull request."
                        }
                        false => "Not watching a pull request for this chat.",
                    };
                    let _ = actions.send(Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: text.into(),
                    }));
                    None
                }
                Effect::StopPullRequestWatch { session, reason } => {
                    if pull_request_watches.stop(session)
                        && let Some(reason) = reason
                    {
                        notify_watch_stopped(actions, reason);
                    }
                    None
                }
                Effect::MovePullRequestWatch { old, new, cwd } => {
                    pull_request_watches.rename(old, new);
                    if pull_request_watches.is_watching(new)
                        && !pull_request_watches.is_watching_dir(new, &cwd)
                        && pull_request_watches.stop(new)
                    {
                        notify_watch_stopped(actions, "the chat moved to another directory");
                    }
                    None
                }
                Effect::CopyText(text) => {
                    let actions = actions.clone();
                    let data = paths.data.clone();
                    tokio::task::spawn_blocking(move || {
                        let history_error = clipboard::record_text(&data, &text)
                            .err()
                            .map(|error| format!("Could not save clipboard history: {error}"));
                        let clipboard_error = clipboard::copy_text(&text).err();
                        if let Some(text) = [history_error, clipboard_error]
                            .into_iter()
                            .flatten()
                            .reduce(|all, next| format!("{all} {next}"))
                        {
                            let _ = actions.send(Action::Notify(Notice {
                                level: NoticeLevel::Error,
                                text,
                            }));
                        }
                    });
                    None
                }
                Effect::ReadClipboard | Effect::ReadClipboardInline => {
                    let inline = matches!(effect, Effect::ReadClipboardInline);
                    match clipboard::read() {
                        Ok(clip) => {
                            let action = if inline {
                                Action::InlineClipboard(clip)
                            } else {
                                Action::Clipboard(clip)
                            };
                            let _ = actions.send(action);
                            None
                        }
                        Err(error) => Some(error),
                    }
                }
                Effect::PasteClipboardText(text) => {
                    let action = prepare_large_paste(state, Action::Paste(text), paths, actions);
                    let _ = actions.send(action);
                    None
                }
                Effect::LoadTheme(name) => {
                    let (theme, warnings) = Theme::load(&paths.config, Some(&name));
                    if theme.name.as_ref() == name {
                        let _ = actions.send(Action::ThemeLoaded {
                            name,
                            theme: theme.for_terminal(color_depth),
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
                Effect::ValidateAttachmentPaths { session, paths } => {
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let (existing, missing): (Vec<_>, Vec<_>) =
                            paths.into_iter().partition(|path| path.exists());
                        let _ =
                            actions.send(Action::Composer(composer::Msg::ValidatedAttachments {
                                session,
                                existing,
                                missing,
                            }));
                    });
                    None
                }
                Effect::LoadClipboardHistory => {
                    let actions = actions.clone();
                    let path = clipboard::history_path(&paths.data);
                    tokio::task::spawn_blocking(move || {
                        let entries = clipboard::load_history(&path);
                        let _ = actions.send(Action::ClipboardHistoryLoaded(entries));
                    });
                    None
                }
                Effect::LoadPromptHistory => {
                    load_prompt_history(paths.prompt_history(), actions.clone());
                    None
                }
                Effect::AppendPromptHistory(text, literal) => {
                    prompt_history::append(&paths.prompt_history(), &text, literal)
                        .err()
                        .map(|error| format!("Could not save prompt history: {error}"))
                }
                Effect::ClearPromptHistory => prompt_history::clear(&paths.prompt_history())
                    .err()
                    .map(|error| format!("Could not clear prompt history: {error}")),
                Effect::ReadPromptStashImages(entry) => {
                    let root = paths.data.clone();
                    let actions = actions.clone();
                    tokio::task::spawn_blocking(move || {
                        let mut images = Vec::new();
                        let mut missing = 0;
                        for image in &entry.images {
                            match read_prompt_stash_image(&root, image) {
                                Some(data) => images.push(hl_core::Attachment::Image {
                                    mime: image.mime.clone(),
                                    data: data.into(),
                                }),
                                None => missing += 1,
                            }
                        }
                        let _ = actions.send(Action::Composer(composer::Msg::StashRestoreReady {
                            entry,
                            images,
                            missing,
                        }));
                    });
                    None
                }
                Effect::PrunePromptStashImages => {
                    prune_prompt_stash_images(&state.prefs(), &paths.data)
                        .err()
                        .map(|error| format!("Could not clean up stashed images: {error}"))
                }
                Effect::SavePrefs => {
                    let write_result = write_prompt_stash_blobs(
                        composer::prompt_stash_blobs(&state.composer),
                        &paths.data,
                    );
                    match write_result {
                        Err(error) => Some(format!("Could not save stashed images: {error}")),
                        Ok(persisted) => {
                            let result = state.prefs().save(&paths.prefs());
                            if result.is_ok() {
                                composer::clear_prompt_stash_blobs(&mut state.composer, &persisted);
                            }
                            result
                                .err()
                                .map(|error| format!("Could not save preferences: {error}"))
                        }
                    }
                }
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
                let _ = actions.send(Action::Notify(Notice {
                    level: NoticeLevel::Error,
                    text,
                }));
            }
        }
    }
}

const SHELL_INPUT_QUEUE_CHUNKS: usize = 64;
const SHELL_INPUT_CHUNK_BYTES: usize = 16 * 1024;

struct ShellProcess {
    input: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    input_queued: Arc<std::sync::atomic::AtomicUsize>,
    killer: Option<Box<dyn ChildKiller + Send + Sync>>,
    master: Option<Box<dyn MasterPty + Send>>,
    remote: Option<RemoteShell>,
    flow: Arc<ShellFlow>,
    exited: bool,
    drained: bool,
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        self.flow.close();
        if let Some(remote) = &mut self.remote {
            remote.close();
        }
        if let Some(killer) = &mut self.killer {
            let _ = killer.kill();
        }
    }
}

fn retire_shell_action(shells: &mut HashMap<shell::PaneId, ShellProcess>, action: &Action) {
    let (pane, exited) = match action {
        Action::Terminal(shell::Msg::Exited(pane, _)) => (*pane, true),
        Action::Terminal(shell::Msg::Drained(pane)) => (*pane, false),
        _ => return,
    };
    let remove = if let Some(process) = shells.get_mut(&pane) {
        if exited {
            process.exited = true;
            process.killer.take();
        } else {
            process.drained = true;
        }
        process.exited && process.drained
    } else {
        false
    };
    if remove {
        shells.remove(&pane);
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

fn direct_local_shell() -> bool {
    std::env::var_os("HYPERLATTICE_TUI_DIRECT_SHELL").is_some_and(|value| !value.is_empty())
}

/// Shell panes outlive the TUI inside the mux daemon, so the open-shell
/// layout is persisted per workspace directory: restarting the TUI in the
/// same directory restores the panes, and the mux reattach logic connects
/// them back to the shells that kept running.
fn shell_layout_path(paths: &Paths) -> Option<PathBuf> {
    use std::hash::{Hash, Hasher};
    let cwd = std::env::current_dir().ok()?;
    let key = cwd.canonicalize().unwrap_or(cwd);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    Some(
        paths
            .data
            .join("shell-layout")
            .join(format!("{:016x}.json", hasher.finish())),
    )
}

fn restorable_shells(tasks: Vec<shell::ShellTask>) -> Vec<shell::RestoredShell> {
    tasks
        .into_iter()
        .filter(|task| !task.ended)
        .map(|task| shell::RestoredShell {
            cwd: task.cwd,
            host: task.host,
            label: Some(task.label),
            manual_label: task.manual_label,
            mux_session: task.mux_session,
            mux_pane: task.mux_pane,
            tab: Some(task.tab),
            new_tab: false,
            active_in_tab: task.active_in_tab,
            active_tab: task.active_tab,
            tab_zoomed: task.tab_zoomed,
            scrollback_offset: task.scrollback_offset,
            scrollback_rows: task.scrollback_rows,
            scrollback_generation: task.scrollback_generation,
            scrollback_anchor: task.scrollback_anchor,
            defer_layout: false,
        })
        .collect()
}

fn encode_restored_split(split: &shell::RestoredSplit) -> serde_json::Value {
    match split {
        shell::RestoredSplit::Leaf(index) => serde_json::json!({ "leaf": index }),
        shell::RestoredSplit::Pair {
            axis,
            first,
            second,
            first_weight,
            second_weight,
        } => serde_json::json!({
            "axis": match axis {
                shell::RestoredSplitAxis::Columns => "columns",
                shell::RestoredSplitAxis::Rows => "rows",
            },
            "first": encode_restored_split(first),
            "second": encode_restored_split(second),
            "first_weight": first_weight,
            "second_weight": second_weight,
        }),
    }
}

fn encode_shell_layout(
    shells: &[shell::RestoredShell],
    splits: &[(usize, shell::RestoredSplit)],
    terminal_focus: bool,
) -> Option<Vec<u8>> {
    let shells = shells
        .iter()
        .map(|shell| {
            serde_json::json!({
                "cwd": shell.cwd.as_ref().map(|cwd| cwd.display().to_string()),
                "host": shell.host,
                "label": shell.label,
                "manual_label": shell.manual_label,
                "mux_session": shell.mux_session,
                "mux_pane": shell.mux_pane,
                "tab": shell.tab,
                "active_in_tab": shell.active_in_tab,
                "active_tab": shell.active_tab,
                "tab_zoomed": shell.tab_zoomed,
                "scrollback_offset": shell.scrollback_offset,
                "scrollback_rows": shell.scrollback_rows,
                "scrollback_generation": shell.scrollback_generation,
                "scrollback_anchor": shell.scrollback_anchor,
            })
        })
        .collect::<Vec<_>>();
    let splits = splits
        .iter()
        .map(|(tab, split)| {
            serde_json::json!({
                "tab": tab,
                "split": encode_restored_split(split),
            })
        })
        .collect::<Vec<_>>();
    let serialized = serde_json::json!({ "version": 2, "shells": shells, "splits": splits, "terminal_focus": terminal_focus });
    serde_json::to_vec(&serialized).ok()
}

fn order_restored_shells(
    shells: Vec<shell::RestoredShell>,
) -> (Vec<shell::RestoredShell>, Option<usize>) {
    let mut groups: Vec<(Option<usize>, Vec<shell::RestoredShell>)> = Vec::new();
    for shell in shells {
        let new_group = match shell.tab {
            Some(tab) => groups
                .last()
                .is_none_or(|(group_tab, _)| *group_tab != Some(tab)),
            None => true,
        };
        if new_group {
            groups.push((shell.tab, Vec::new()));
        }
        let Some((_, group)) = groups.last_mut() else {
            continue;
        };
        group.push(shell);
    }
    for (_, group) in &mut groups {
        group.sort_by_key(|shell| shell.active_in_tab);
    }
    let active_tab = groups
        .iter()
        .position(|(_, group)| group.iter().any(|shell| shell.active_tab));
    (
        groups.into_iter().flat_map(|(_, group)| group).collect(),
        active_tab,
    )
}

fn restore_tab_splits(
    restored: &[shell::RestoredShell],
    splits: Vec<(usize, shell::RestoredSplit)>,
    restore_tab_base: usize,
) -> Vec<shell::RestoredTabSplit> {
    let mut positions = HashMap::new();
    let mut group = 0;
    let mut seen_group = false;
    for shell in restored {
        if shell.new_tab {
            if seen_group {
                group += 1;
            }
            seen_group = true;
        }
        if let Some(tab) = shell.tab {
            positions.entry(tab).or_insert(group);
        }
    }
    splits
        .into_iter()
        .filter_map(|(tab, split)| {
            positions.get(&tab).map(|position| shell::RestoredTabSplit {
                tab: restore_tab_base + *position,
                split,
            })
        })
        .collect()
}

fn mark_restore_tab_boundaries(shells: Vec<shell::RestoredShell>) -> Vec<shell::RestoredShell> {
    let mut previous_tab = None;
    let mut first = true;
    shells
        .into_iter()
        .map(|mut restored| {
            restored.new_tab = match restored.tab {
                Some(tab) => first || previous_tab != Some(tab),
                None => true,
            };
            first = false;
            previous_tab = restored.tab;
            restored
        })
        .collect()
}

const LAYOUT_PERSIST_INTERVAL: Duration = Duration::from_millis(250);

struct ShellLayoutPersister {
    last_queued: Option<Vec<u8>>,
    last_write_ok: tokio::sync::watch::Receiver<bool>,
    last_check: Option<Instant>,
    tx: tokio::sync::watch::Sender<Option<(PathBuf, Vec<u8>)>>,
    worker: tokio::task::JoinHandle<()>,
}

impl ShellLayoutPersister {
    fn new(initial: Option<Vec<u8>>) -> Self {
        let (tx, mut rx) = tokio::sync::watch::channel::<Option<(PathBuf, Vec<u8>)>>(None);
        let (result, last_write_ok) = tokio::sync::watch::channel(true);
        let worker = tokio::spawn(async move {
            // changed() drains the final unseen value before reporting closure.
            while rx.changed().await.is_ok() {
                let next = rx.borrow_and_update().clone();
                if let Some((path, bytes)) = next {
                    let written = tokio::task::spawn_blocking(move || {
                        persist_shell_layout_bytes(&path, &bytes)
                    })
                    .await;
                    result.send_replace(matches!(written, Ok(Ok(()))));
                }
            }
        });
        Self {
            last_queued: initial,
            last_write_ok,
            last_check: None,
            tx,
            worker,
        }
    }

    fn maybe_persist(&mut self, paths: &Paths, state: &AppState, urgent: bool) {
        if shell::layout_restore_pending(&state.terminal) {
            return;
        }
        if !urgent
            && self
                .last_check
                .is_some_and(|at| at.elapsed() < LAYOUT_PERSIST_INTERVAL)
        {
            return;
        }
        self.last_check = Some(Instant::now());
        let Some(bytes) = encode_current_shell_layout(state) else {
            return;
        };
        if self.last_queued.as_deref() == Some(bytes.as_slice()) && *self.last_write_ok.borrow() {
            return;
        }
        let Some(path) = shell_layout_path(paths) else {
            return;
        };
        self.last_queued = Some(bytes.clone());
        let _ = self.tx.send(Some((path, bytes)));
    }

    async fn flush_sync(self, paths: &Paths, state: &AppState) {
        let Self {
            last_queued,
            last_write_ok,
            tx,
            worker,
            ..
        } = self;
        drop(tx);
        let drained = worker.await.is_ok();
        if shell::layout_restore_pending(&state.terminal) {
            return;
        }
        let Some(bytes) = encode_current_shell_layout(state) else {
            return;
        };
        if drained && *last_write_ok.borrow() && last_queued.as_deref() == Some(bytes.as_slice()) {
            return;
        }
        let Some(path) = shell_layout_path(paths) else {
            return;
        };
        let _ = persist_shell_layout_bytes(&path, &bytes);
    }
}

fn is_urgent_layout_action(action: &Action) -> bool {
    match action {
        Action::Command(_) | Action::Focus(_) => true,
        Action::Terminal(msg) => !matches!(
            msg,
            shell::Msg::Output { .. }
                | shell::Msg::Key(_)
                | shell::Msg::Mouse(_)
                | shell::Msg::Paste(_)
        ),
        _ => false,
    }
}

fn encode_current_shell_layout(state: &AppState) -> Option<Vec<u8>> {
    let shells = restorable_shells(shell::shell_tasks(&state.terminal));
    let splits = shell::shell_split_layouts(&state.terminal);
    let terminal_focus = state.focus == crate::app::Focus::Terminal;
    encode_shell_layout(&shells, &splits, terminal_focus)
}

fn persist_shell_layout_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;
    tempfile::NamedTempFile::new_in(parent).and_then(|mut temporary| {
        temporary.write_all(bytes)?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)
    })?;
    Ok(())
}

fn layout_string(value: &serde_json::Value, key: &str, max_len: usize) -> Option<String> {
    value[key]
        .as_str()
        .filter(|text| !text.is_empty() && text.len() <= max_len)
        .filter(|text| !text.chars().any(char::is_control))
        .map(str::to_owned)
}

fn layout_mux_id(value: &serde_json::Value, key: &str, prefix: &str) -> Option<String> {
    layout_string(value, key, 256).filter(|text| {
        text.strip_prefix(prefix)
            .is_some_and(|suffix| suffix.parse::<uuid::Uuid>().is_ok())
    })
}

fn decode_restored_split(value: &serde_json::Value, depth: usize) -> Option<shell::RestoredSplit> {
    if depth > 32 {
        return None;
    }
    if let Some(index) = value["leaf"].as_u64() {
        return usize::try_from(index).ok().map(shell::RestoredSplit::Leaf);
    }
    let axis = match value["axis"].as_str() {
        Some("columns") => shell::RestoredSplitAxis::Columns,
        Some("rows") => shell::RestoredSplitAxis::Rows,
        _ => return None,
    };
    let weight = |key: &str| {
        value[key]
            .as_u64()
            .and_then(|weight| u16::try_from(weight).ok())
            .filter(|weight| *weight > 0)
    };
    Some(shell::RestoredSplit::Pair {
        axis,
        first: Box::new(decode_restored_split(&value["first"], depth + 1)?),
        second: Box::new(decode_restored_split(&value["second"], depth + 1)?),
        first_weight: weight("first_weight")?,
        second_weight: weight("second_weight")?,
    })
}

fn decode_shell_layout(
    bytes: &[u8],
) -> (
    Vec<shell::RestoredShell>,
    Vec<(usize, shell::RestoredSplit)>,
    bool,
) {
    let Ok(saved) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return (Vec::new(), Vec::new(), false);
    };
    let shells = saved["shells"]
        .as_array()
        .map(|shells| {
            shells
                .iter()
                .map(|entry| {
                    if entry.is_string() || entry.is_null() {
                        return shell::RestoredShell {
                            cwd: entry.as_str().map(PathBuf::from),
                            host: None,
                            label: None,
                            manual_label: false,
                            mux_session: None,
                            mux_pane: None,
                            tab: None,
                            new_tab: false,
                            active_in_tab: false,
                            active_tab: false,
                            tab_zoomed: false,
                            scrollback_offset: 0,
                            scrollback_rows: 0,
                            scrollback_generation: 0,
                            scrollback_anchor: Vec::new(),
                            defer_layout: false,
                        };
                    }
                    let label = layout_string(entry, "label", 256);
                    shell::RestoredShell {
                        cwd: layout_string(entry, "cwd", 4096).map(PathBuf::from),
                        host: layout_string(entry, "host", 255),
                        manual_label: entry["manual_label"].as_bool().unwrap_or(false)
                            && label.is_some(),
                        label,
                        mux_session: layout_mux_id(entry, "mux_session", "session:"),
                        mux_pane: layout_mux_id(entry, "mux_pane", "pane:"),
                        tab: entry["tab"]
                            .as_u64()
                            .and_then(|tab| usize::try_from(tab).ok())
                            .filter(|tab| *tab < 1024),
                        new_tab: false,
                        active_in_tab: entry["active_in_tab"].as_bool().unwrap_or(false),
                        active_tab: entry["active_tab"].as_bool().unwrap_or(false),
                        tab_zoomed: entry["tab_zoomed"].as_bool().unwrap_or(false),
                        scrollback_offset: entry["scrollback_offset"]
                            .as_u64()
                            .and_then(|offset| usize::try_from(offset).ok())
                            .unwrap_or(0),
                        scrollback_rows: entry["scrollback_rows"]
                            .as_u64()
                            .and_then(|rows| usize::try_from(rows).ok())
                            .unwrap_or(0),
                        scrollback_generation: entry["scrollback_generation"].as_u64().unwrap_or(0),
                        scrollback_anchor: entry["scrollback_anchor"]
                            .as_array()
                            .map(|rows| {
                                rows.iter()
                                    .filter_map(serde_json::Value::as_u64)
                                    .take(64)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        defer_layout: false,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let mut used_tabs = std::collections::HashSet::new();
    let splits = saved["splits"]
        .as_array()
        .map(|splits| {
            splits
                .iter()
                .filter_map(|entry| {
                    let tab = entry["tab"]
                        .as_u64()
                        .and_then(|tab| usize::try_from(tab).ok())?;
                    if !used_tabs.insert(tab) {
                        return None;
                    }
                    decode_restored_split(&entry["split"], 0).map(|split| (tab, split))
                })
                .collect()
        })
        .unwrap_or_default();
    let terminal_focus = saved["terminal_focus"].as_bool().unwrap_or(true);
    (shells, splits, terminal_focus)
}

struct SavedShellLayout {
    shells: Vec<shell::RestoredShell>,
    splits: Vec<(usize, shell::RestoredSplit)>,
    terminal_focus: bool,
    bytes: Vec<u8>,
}

// Restore actions run first in subsequent batches. Keep the saved layout intact
// through the batch that queues them, even if it also contains Quit.
fn prepare_shell_restore(
    state: &AppState,
    pending_restore: &mut Option<SavedShellLayout>,
    pending: &mut VecDeque<Action>,
) -> bool {
    if pending_restore.is_none() {
        return pending.is_empty();
    }
    if app::chat_session_settled(state)
        && let Some(saved_layout) = pending_restore.take()
    {
        let restored_shells = saved_layout.shells;
        let restored_splits = saved_layout.splits;
        let terminal_focus = saved_layout.terminal_focus;
        let restore_tab_base = shell::tab_count(&state.terminal);
        let split_tabs = restored_splits
            .iter()
            .map(|(tab, _)| *tab)
            .collect::<std::collections::HashSet<_>>();
        let has_split_layout = !split_tabs.is_empty();
        let mut restored_shells = restored_shells;
        for shell in &mut restored_shells {
            shell.defer_layout = shell.tab.is_some_and(|tab| split_tabs.contains(&tab));
        }
        let (ordered, active_tab) = order_restored_shells(restored_shells);
        let restored = mark_restore_tab_boundaries(ordered);
        let restored_splits = restore_tab_splits(&restored, restored_splits, restore_tab_base);
        for restored in restored {
            pending.push_back(Action::Terminal(shell::Msg::RestoreShell(restored)));
        }
        if has_split_layout {
            pending.push_back(Action::Terminal(shell::Msg::RestoreTabSplits(
                restored_splits,
            )));
        }
        if let Some(active_tab) = active_tab {
            pending.push_back(Action::Command(crate::commands::Command::with_arg(
                "terminal.selectTab",
                (restore_tab_base + active_tab + 1).to_string(),
            )));
        }
        pending.push_back(Action::Focus(if terminal_focus {
            crate::app::Focus::Terminal
        } else {
            crate::app::Focus::Composer
        }));
    }
    false
}

fn read_shell_layout(paths: &Paths) -> Option<SavedShellLayout> {
    let path = shell_layout_path(paths)?;
    let bytes = std::fs::read(&path).ok()?;
    let (shells, splits, terminal_focus) = decode_shell_layout(&bytes);
    Some(SavedShellLayout {
        shells,
        splits,
        terminal_focus,
        bytes,
    })
}

fn interactive_shell_args(shell: &Path) -> &'static [&'static str] {
    let name = shell.file_name();
    if !cfg!(windows) && name.is_some_and(|name| name == "zsh") {
        return &["-o", "nopromptsp"];
    }
    if cfg!(target_os = "macos") && name.is_some_and(|name| name == "bash") {
        return &["-l"];
    }
    &[]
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
    let mut command = CommandBuilder::new(&program);
    for arg in interactive_shell_args(Path::new(&program)) {
        command.arg(arg);
    }
    command.env("TERM", "xterm-256color");
    let effective_cwd = cwd
        .filter(|path| path.is_dir() && !crate::paths::is_system_dir(path))
        .map(Path::to_path_buf)
        .or_else(dirs::home_dir);
    if let Some(cwd) = effective_cwd {
        command.cwd(cwd);
    }
    let mut child = pty
        .slave
        .spawn_command(command)
        .map_err(|err| err.to_string())?;
    drop(pty.slave);
    let killer = child.clone_killer();

    let output = actions.clone();
    let flow = Arc::new(ShellFlow::new());
    let reading = Arc::clone(&flow);
    std::thread::spawn(move || {
        loop {
            let mut bytes = reading.buffer();
            let Ok(count) = reader.read(&mut bytes[..]) else {
                break;
            };
            let len = bytes.len();
            if count == 0
                || !reading.take(len)
                || output
                    .send(Action::Terminal(shell::Msg::Output {
                        pane,
                        bytes: bytes.freeze(),
                        len: count,
                    }))
                    .is_err()
            {
                break;
            }
        }
        let _ = output.send(Action::Terminal(shell::Msg::Drained(pane)));
    });
    let (input, queued) = std::sync::mpsc::sync_channel::<Vec<u8>>(SHELL_INPUT_QUEUE_CHUNKS);
    let input_queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let writer_queued = Arc::clone(&input_queued);
    std::thread::spawn(move || {
        for bytes in queued {
            writer_queued.fetch_sub(1, Ordering::Relaxed);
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
        let status = child
            .wait()
            .ok()
            .and_then(|status| status.signal().is_none().then(|| status.exit_code()));
        let _ = ended.send(Action::Terminal(shell::Msg::Exited(pane, status)));
    });
    Ok(ShellProcess {
        input: Some(input),
        input_queued,
        killer: Some(killer),
        master: Some(pty.master),
        remote: None,
        flow,
        exited: false,
        drained: false,
    })
}

fn shell_operation(
    shells: &mut HashMap<shell::PaneId, ShellProcess>,
    actions: &ActionSender,
    paths: &Paths,
    operation: shell::Operation,
) -> Option<String> {
    match operation {
        shell::Operation::Spawn {
            pane,
            cwd,
            rows,
            cols,
            host,
            requirements,
            mux_session,
            mux_pane,
            scrollback,
        } => {
            let mux_host = match host {
                Some(host) => Some(ShellHost::Remote(host)),
                None if direct_local_shell() => None,
                None => Some(ShellHost::Local),
            };
            if let Some(host) = mux_host {
                let flow = Arc::new(ShellFlow::new());
                let remote = open_remote_shell(
                    pane,
                    host,
                    requirements,
                    cwd,
                    mux_session.zip(mux_pane),
                    rows,
                    cols,
                    scrollback,
                    actions.clone(),
                    paths.clone(),
                    SHELL_INPUT_QUEUE_CHUNKS,
                    Arc::clone(&flow),
                );
                let input = remote.input.clone();
                let input_queued = Arc::clone(&remote.input_queued);
                shells.insert(
                    pane,
                    ShellProcess {
                        input,
                        input_queued,
                        killer: None,
                        master: None,
                        remote: Some(remote),
                        flow,
                        exited: false,
                        drained: false,
                    },
                );
                return None;
            }
            match open_shell(pane, cwd.as_deref(), pty_size(rows, cols), actions) {
                Ok(process) => {
                    shells.insert(pane, process);
                    None
                }
                Err(err) => {
                    let _ = actions.send(Action::Terminal(shell::Msg::Exited(pane, None)));
                    Some(format!("Could not start a shell: {err}"))
                }
            }
        }
        shell::Operation::Resize { pane, rows, cols } => {
            let shell = shells.get(&pane)?;
            if let Some(remote) = &shell.remote {
                remote.resize(rows, cols);
                return None;
            }
            shell
                .master
                .as_ref()
                .and_then(|master| master.resize(pty_size(rows, cols)).err())
                .map(|err| format!("Could not resize the shell: {err}"))
        }
        shell::Operation::Write { pane, bytes } => {
            if bytes.is_empty() {
                return None;
            }
            let chunks = bytes.chunks(SHELL_INPUT_CHUNK_BYTES);
            let needed = chunks.len();
            if let Some(shell) = shells.get(&pane)
                && let Some(input) = &shell.input
            {
                let queued = shell.input_queued.load(Ordering::Relaxed);
                if needed > SHELL_INPUT_QUEUE_CHUNKS || queued + needed > SHELL_INPUT_QUEUE_CHUNKS {
                    return Some(format!("Shell {} input queue is full", pane.number()));
                }
                let mut accepted = 0;
                for chunk in chunks {
                    match input.try_send(chunk.to_vec()) {
                        Ok(()) => accepted += 1,
                        Err(std::sync::mpsc::TrySendError::Full(_)) => {
                            shell.input_queued.fetch_add(accepted, Ordering::Relaxed);
                            return Some(format!("Shell {} input queue is full", pane.number()));
                        }
                        Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                    }
                }
                shell.input_queued.fetch_add(accepted, Ordering::Relaxed);
            }
            None
        }
        shell::Operation::Acknowledge { pane, bytes } => {
            if let Some(shell) = shells.get(&pane) {
                shell.flow.finish(bytes);
            }
            None
        }
        shell::Operation::Close(pane) => {
            if let Some(process) = shells.get(&pane)
                && let Some(remote) = &process.remote
            {
                remote.kill();
            }
            shells.remove(&pane);
            None
        }
    }
}

fn atomic_write_path(path: &Path) -> PathBuf {
    let mut resolved = path.to_path_buf();
    for _ in 0..16 {
        let Ok(metadata) = std::fs::symlink_metadata(&resolved) else {
            break;
        };
        if !metadata.file_type().is_symlink() {
            break;
        }
        let Ok(target) = std::fs::read_link(&resolved) else {
            break;
        };
        resolved = if target.is_absolute() {
            target
        } else {
            resolved
                .parent()
                .map_or_else(|| target.clone(), |parent| parent.join(&target))
        };
    }
    resolved
}

fn save_keybinding(
    path: &Path,
    key: &str,
    command: &str,
    arg: Option<&str>,
    when: Option<&str>,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| format!("Could not create {}: {err}", parent.display()))?;
    }
    let mut existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("Could not read {}: {err}", path.display())),
    };
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str("\n[[bind]]\n");
    existing.push_str(&format!("key = {:?}\n", key));
    existing.push_str(&format!("command = {:?}\n", command));
    if let Some(arg) = arg {
        existing.push_str(&format!("arg = {:?}\n", arg));
    }
    if let Some(when) = when {
        existing.push_str(&format!("when = {:?}\n", when));
    }
    let path = atomic_write_path(path);
    let parent = path
        .parent()
        .ok_or_else(|| format!("Could not write {}: no parent directory", path.display()))?;
    let mut file = match tempfile::NamedTempFile::new_in(parent) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return std::fs::write(&path, existing)
                .map_err(|err| format!("Could not write {}: {err}", path.display()));
        }
        Err(err) => return Err(format!("Could not write {}: {err}", path.display())),
    };
    file.write_all(existing.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|err| format!("Could not write {}: {err}", path.display()))?;
    file.persist(&path)
        .map_err(|err| format!("Could not write {}: {err}", path.display()))?;
    Ok(())
}

fn executable(name: &str) -> PathBuf {
    if cfg!(windows)
        && let Some(path) =
            hl_engine::process::path_with_user_bins().or_else(|| std::env::var_os("PATH"))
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
    let mut last_error = None;
    for name in provider.cli_binaries() {
        let binary = executable(name);
        let mut command = hl_engine::process::command(&binary);
        command.arg("--version").kill_on_drop(true);
        match tokio::time::timeout(Duration::from_secs(4), command.output()).await {
            Ok(Ok(output)) if output.status.success() => {
                let text = String::from_utf8_lossy(&output.stdout);
                return text
                    .lines()
                    .map(str::trim)
                    .find(|line| !line.is_empty())
                    .map_or_else(
                        || format!("{} · Version unavailable", binary.display()),
                        |line| format!("{} · {line}", binary.display()),
                    );
            }
            Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                last_error = Some(format!("{} · Version check timed out", binary.display()));
                break;
            }
            _ => {
                last_error = Some(format!("{} · Version unavailable", binary.display()));
                break;
            }
        }
    }
    last_error.unwrap_or_else(|| "Binary not found".into())
}

fn git_command(cwd: &Path) -> std::process::Command {
    let mut command = hl_engine::process::git_command();
    command.current_dir(cwd).args([
        "--no-pager",
        "--no-optional-locks",
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
    ]);
    command
}

fn git_error(output: &std::process::Output) -> String {
    let error = String::from_utf8_lossy(&output.stderr);
    error
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .map_or_else(
            || format!("Git exited with {}.", output.status),
            str::to_owned,
        )
}

fn git_path(bytes: &[u8]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    {
        std::str::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|_| "Git returned a path with invalid UTF-8.".into())
    }
}

fn git_review(request: &review::Request) -> Result<review::Reply, String> {
    match &request.query {
        review::Query::Status => {
            let root = git_command(&request.cwd)
                .args(["rev-parse", "--show-toplevel"])
                .output()
                .map_err(|error| format!("Could not run Git: {error}"))?;
            if !root.status.success() {
                return Err(git_error(&root));
            }
            let root_bytes = root.stdout.strip_suffix(b"\n").unwrap_or(&root.stdout);
            let root = git_path(root_bytes.strip_suffix(b"\r").unwrap_or(root_bytes))?;
            let output = git_command(&root)
                .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
                .output()
                .map_err(|error| format!("Could not read Git changes: {error}"))?;
            if !output.status.success() {
                return Err(git_error(&output));
            }
            let mut fields = output
                .stdout
                .split_inclusive(|byte| *byte == 0)
                .map(|field| field.strip_suffix(&[0]).unwrap_or(field));
            let mut files = Vec::new();
            while let Some(field) = fields.next() {
                let [staged, unstaged, b' ', path @ ..] = field else {
                    return Err("Git returned an invalid status entry.".into());
                };
                let status = [*staged, *unstaged];
                let previous = if status.iter().any(|code| matches!(code, b'R' | b'C')) {
                    Some(git_path(
                        fields.next().ok_or("Git omitted the previous path.")?,
                    )?)
                } else {
                    None
                };
                files.push(review::Change {
                    status,
                    path: git_path(path)?,
                    previous,
                });
            }
            Ok(review::Reply::Status { root, files })
        }
        review::Query::Patch(file) => git_patch(&request.cwd, file).map(review::Reply::Patch),
        review::Query::Stage(path) => {
            let output = git_command(&request.cwd)
                .args(["add", "--"])
                .arg(path)
                .output()
                .map_err(|error| format!("Could not stage file: {error}"))?;
            if !output.status.success() {
                return Err(git_error(&output));
            }
            git_review(&review::Request {
                id: request.id,
                cwd: request.cwd.clone(),
                query: review::Query::Status,
            })
        }
        review::Query::Unstage(path) => {
            let output = git_command(&request.cwd)
                .args(["reset", "HEAD", "--"])
                .arg(path)
                .output()
                .map_err(|error| format!("Could not unstage file: {error}"))?;
            if !output.status.success() {
                return Err(git_error(&output));
            }
            git_review(&review::Request {
                id: request.id,
                cwd: request.cwd.clone(),
                query: review::Query::Status,
            })
        }
        review::Query::Discard(path) => {
            let output = git_command(&request.cwd)
                .args(["checkout", "--"])
                .arg(path)
                .output()
                .map_err(|error| format!("Could not discard changes: {error}"))?;
            if !output.status.success() {
                return Err(git_error(&output));
            }
            git_review(&review::Request {
                id: request.id,
                cwd: request.cwd.clone(),
                query: review::Query::Status,
            })
        }
    }
}

struct CappedOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_truncated: bool,
}

fn capped_pipe(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
) -> thread::JoinHandle<io::Result<(Vec<u8>, bool)>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut truncated = false;
        let mut chunk = [0; IO_CHUNK_BYTES];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => return Ok((bytes, truncated)),
                Ok(count) => {
                    let room = limit.saturating_sub(bytes.len());
                    bytes.extend_from_slice(&chunk[..count.min(room)]);
                    truncated |= count > room;
                }
                Err(error) => return Err(error),
            }
        }
    })
}

fn capped_output(
    command: &mut std::process::Command,
    stdout_limit: usize,
    stderr_limit: usize,
) -> io::Result<CappedOutput> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stderr = child
        .stderr
        .take()
        .map(|pipe| capped_pipe(pipe, stderr_limit));
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("child stdout was unavailable"))?;
    let mut stdout_bytes = Vec::new();
    let mut stdout_truncated = false;
    let mut chunk = [0; IO_CHUNK_BYTES];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                let room = stdout_limit.saturating_sub(stdout_bytes.len());
                stdout_bytes.extend_from_slice(&chunk[..count.min(room)]);
                if count > room {
                    stdout_truncated = true;
                    let _ = child.kill();
                    break;
                }
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        }
    }
    let status = child.wait()?;
    let (stderr, _) = match stderr {
        Some(task) => task
            .join()
            .map_err(|_| io::Error::other("stderr reader panicked"))??,
        None => (Vec::new(), false),
    };
    Ok(CappedOutput {
        status,
        stdout: stdout_bytes,
        stderr,
        stdout_truncated,
    })
}

fn capped_git_error(output: &CappedOutput) -> String {
    let error = String::from_utf8_lossy(&output.stderr);
    error
        .lines()
        .next()
        .filter(|line| !line.is_empty())
        .map_or_else(
            || format!("Git exited with {}.", output.status),
            str::to_owned,
        )
}

fn git_patch(cwd: &Path, file: &review::Change) -> Result<String, String> {
    let untracked = file.status == *b"??";
    let mut sections = Vec::new();
    for (index, status) in file.status.into_iter().enumerate() {
        if status == b' ' || (untracked && index == 1) {
            continue;
        }
        let mut args = Vec::<OsString>::new();
        if untracked {
            args.push("--no-index".into());
        } else if index == 0 {
            args.push("--cached".into());
        }
        args.push("--".into());
        if untracked {
            args.push("/dev/null".into());
        }
        if let Some(previous) = &file.previous {
            args.push(previous.as_os_str().to_owned());
        }
        args.push(file.path.as_os_str().to_owned());
        let output = capped_output(
            git_command(cwd)
                .args(["diff", "--no-color", "--no-ext-diff", "--no-textconv"])
                .args(args),
            256 * 1024,
            64 * 1024,
        )
        .map_err(|error| format!("Could not read the patch: {error}"))?;
        if !(output.status.success()
            || untracked && output.status.code() == Some(1)
            || output.stdout_truncated)
        {
            return Err(capped_git_error(&output));
        }
        if !output.stdout.is_empty() {
            let label = if untracked {
                "Untracked"
            } else if index == 0 {
                "Staged"
            } else {
                "Unstaged"
            };
            let patch =
                String::from_utf8_lossy(&output.stdout[..output.stdout.len().min(256 * 1024)]);
            let mut lines = patch.lines();
            let mut text = format!("{label}\n\n");
            for line in lines.by_ref().take(10_000) {
                for c in line.chars() {
                    match c {
                        '\t' => text.push('\t'),
                        c if c.is_control() => text.extend(c.escape_default()),
                        c => text.push(c),
                    }
                }
                text.push('\n');
            }
            if lines.next().is_some() || output.stdout_truncated {
                text.push_str("\nPatch truncated.\n");
            }
            sections.push(text);
        }
    }
    Ok(if sections.is_empty() {
        "Git has no textual changes for this file. Press Esc and refresh the list.".into()
    } else {
        sections.join("\n")
    })
}

fn git_project_files(cwd: &Path, limit: usize) -> Option<Vec<String>> {
    let mut child = hl_engine::process::git_command()
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let mut reader = io::BufReader::new(stdout);
    let mut paths = Vec::new();
    let mut pending = Vec::new();
    let mut entry = Vec::new();
    let mut stopped_at_limit = false;
    loop {
        if paths.len() >= limit {
            stopped_at_limit = true;
            break;
        }
        entry.clear();
        match reader.read_until(0, &mut entry) {
            Ok(0) => {
                append_existing_files(cwd, &mut pending, &mut paths, limit);
                break;
            }
            Ok(_) => {
                if entry.last() == Some(&0) {
                    entry.pop();
                }
                if !entry.is_empty()
                    && let Ok(path) = std::str::from_utf8(&entry)
                {
                    pending.push(path.to_owned());
                }
                if pending.len() == 256 {
                    append_existing_files(cwd, &mut pending, &mut paths, limit);
                }
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    if stopped_at_limit {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    (stopped_at_limit || status.success()).then_some(paths)
}

fn append_existing_files(
    cwd: &Path,
    pending: &mut Vec<String>,
    paths: &mut Vec<String>,
    limit: usize,
) {
    let candidates = std::mem::take(pending);
    let mut existing: Vec<String> = candidates
        .par_iter()
        .filter(|path| cwd.join(path).is_file())
        .cloned()
        .collect();
    paths.append(&mut existing);
    paths.truncate(limit);
}

fn scans_project_dir(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    !name.starts_with('.') && name != "node_modules"
}

fn project_files(cwd: &Path) -> io::Result<Vec<String>> {
    const LIMIT: usize = 4096;
    let mut paths = if let Some(paths) = git_project_files(cwd, LIMIT) {
        paths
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
                let generated_root = dir == cwd
                    && matches!(
                        entry.file_name().to_string_lossy().as_ref(),
                        "target" | "vendor" | "dist" | "build" | "out"
                    );
                if kind.is_dir() && scans_project_dir(&entry.file_name()) && !generated_root {
                    dirs.push_back(path);
                } else if kind.is_file()
                    && let Some(path) = path.strip_prefix(cwd).ok().and_then(Path::to_str)
                {
                    result.push(path.replace('\\', "/"));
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

enum InputControl {
    Pause(tokio::sync::oneshot::Sender<()>),
    Resume,
}

async fn pump_input(
    actions: ActionSender,
    mut control: mpsc::UnboundedReceiver<InputControl>,
) -> io::Result<()> {
    loop {
        let mut events = EventStream::new();
        let paused = loop {
            tokio::select! {
                event = events.next() => {
                    let Some(event) = event else {
                        return Ok(());
                    };
                    let action = match event? {
                        Event::Key(key) if key.kind != KeyEventKind::Release => Action::Key(key),
                        Event::Mouse(mouse) => Action::Mouse(mouse),
                        Event::FocusGained => Action::Terminal(shell::Msg::Focus(true)),
                        Event::FocusLost => Action::Terminal(shell::Msg::Focus(false)),
                        Event::Paste(text) => Action::Paste(text),
                        Event::Resize(width, height) => Action::Resize(width, height),
                        _ => continue,
                    };
                    if actions.send(action).is_err() {
                        return Ok(());
                    }
                }
                message = control.recv() => match message {
                    Some(InputControl::Pause(done)) => break done,
                    Some(InputControl::Resume) => {}
                    None => return Ok(()),
                },
            }
        };
        drop(events);
        let _ = paused.send(());
        loop {
            match control.recv().await {
                Some(InputControl::Resume) => break,
                Some(InputControl::Pause(done)) => {
                    let _ = done.send(());
                }
                None => return Ok(()),
            }
        }
    }
}

fn launch_command(launch: &NativeLaunch) -> tokio::process::Command {
    let program = executable(&launch.program);
    let batch = program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    let mut command = tokio::process::Command::new(&program);
    for arg in &launch.args {
        if batch {
            command.arg(arg.replace(['\r', '\n'], " "));
        } else {
            command.arg(arg);
        }
    }
    for key in &launch.env_remove {
        command.env_remove(key);
    }
    command.envs(launch.env.iter().map(|(key, value)| (key, value)));
    if let Some(cwd) = &launch.cwd {
        command.current_dir(cwd);
    }
    command
}

async fn hand_off(
    terminal: &mut Terminal<BatchBackend<Stdout>>,
    input: &mpsc::UnboundedSender<InputControl>,
    launch: &NativeLaunch,
) -> Result<bool, String> {
    let (done, paused) = tokio::sync::oneshot::channel();
    if input.send(InputControl::Pause(done)).is_ok() {
        let _ = paused.await;
    }
    restore_terminal();
    let mut out = stdout();
    let _ = writeln!(
        out,
        "\n  Hyperlattice → {}\n  Exit the CLI to return to Hyperlattice.\n",
        launch.title
    );
    let _ = out.flush();
    let status = launch_command(launch).status().await;
    let entered = enter_modes().and_then(|()| terminal.clear());
    let _ = input.send(InputControl::Resume);
    entered.map_err(|error| format!("Could not restore the screen: {error}"))?;
    match status {
        Ok(status) => Ok(status.success()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(format!(
            "Could not find `{}`. Install it or add it to PATH",
            launch.program
        )),
        Err(error) => Err(format!("Could not start {}: {error}", launch.program)),
    }
}

fn attention_alert_bytes() -> &'static [u8] {
    attention_alert_bytes_for(std::env::var_os("KONSOLE_VERSION").is_some())
}

fn attention_alert_bytes_for(konsole: bool) -> &'static [u8] {
    const OSC9_ALERT: &[u8] = b"\x07\x1b]9;Hyperlattice needs attention\x07";
    const OSC777_ALERT: &[u8] = b"\x07\x1b]777;notify;Hyperlattice;Attention needed\x07";
    // Keep the terminal bell for every terminal, then emit exactly one
    // terminal-native desktop notification form. Konsole recognizes OSC 777,
    // while OSC 9 is the broader default for other supporting terminals.
    // Sending both formats creates duplicate alerts in terminals that know both.
    if konsole { OSC777_ALERT } else { OSC9_ALERT }
}

fn merge_engine_event(current: &mut EngineEvent, next: EngineEvent) -> Option<EngineEvent> {
    match (current, next) {
        (
            EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(text),
            },
            EngineEvent::Agent {
                session: next_session,
                event: AgentEvent::TextDelta(next_text),
            },
        ) if session == &next_session => {
            text.push_str(&next_text);
            None
        }
        (
            EngineEvent::Agent {
                session,
                event: AgentEvent::ThoughtDelta(text),
            },
            EngineEvent::Agent {
                session: next_session,
                event: AgentEvent::ThoughtDelta(next_text),
            },
        ) if session == &next_session => {
            text.push_str(&next_text);
            None
        }
        (
            EngineEvent::Agent {
                session,
                event: AgentEvent::ToolUpdate(update),
            },
            EngineEvent::Agent {
                session: next_session,
                event: AgentEvent::ToolUpdate(next_update),
            },
        ) if session == &next_session && update.id == next_update.id => {
            if next_update.status.is_some() {
                update.status = next_update.status;
            }
            if next_update.title.is_some() {
                update.title = next_update.title;
            }
            if next_update.content.is_some() {
                update.content = next_update.content;
            }
            None
        }
        (_, next) => Some(next),
    }
}

async fn pump_engine(mut events: mpsc::UnboundedReceiver<EngineEvent>, actions: ActionSender) {
    while let Some(first) = events.recv().await {
        let mut batch = vec![first];
        while batch.len() < MAX_BATCH {
            let Ok(next) = events.try_recv() else {
                break;
            };
            if let Some(last) = batch.last_mut() {
                if let Some(next) = merge_engine_event(last, next) {
                    batch.push(next);
                } else {
                    continue;
                }
            }
        }
        for event in batch {
            if actions.send(Action::Engine(event)).is_err() {
                return;
            }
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

struct HandoffRunResult {
    message: String,
    local_import: Option<(String, PathBuf, Vec<AgentEvent>)>,
}

fn format_transfer_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn compact_handoff_output(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return "remote handoff completed".into();
    }
    let mut compact = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.chars().count() > 240 {
        compact = compact.chars().take(239).collect::<String>() + "…";
    }
    compact
}

struct HandoffEffectRequest {
    session: hl_core::SessionId,
    node: String,
    cwd: PathBuf,
    title: String,
    provider: Option<String>,
    native_id: Option<String>,
    transcript_path: PathBuf,
    paths: Paths,
    actions: ActionSender,
}

fn run_handoff_effect(request: HandoffEffectRequest) {
    let HandoffEffectRequest {
        session,
        node,
        cwd,
        title,
        provider,
        native_id,
        transcript_path,
        paths,
        actions,
    } = request;
    let result = create_and_transfer_handoff(
        &node,
        &cwd,
        &title,
        provider.as_deref(),
        native_id.as_deref(),
        &transcript_path,
        &paths,
    );
    match result {
        Ok(result) => {
            if let Some((title, cwd, events)) = result.local_import {
                let _ = actions.send(Action::SessionImported {
                    title,
                    cwd,
                    events,
                    provider,
                    native_id,
                    archive_source: Some(session),
                });
            }
            let _ = actions.send(Action::Notify(Notice {
                level: NoticeLevel::Success,
                text: result.message,
            }));
        }
        Err(error) => {
            let _ = actions.send(Action::Notify(Notice {
                level: NoticeLevel::Error,
                text: error,
            }));
        }
    }
}

fn create_and_transfer_handoff(
    node: &str,
    cwd: &Path,
    title: &str,
    provider: Option<&str>,
    native_id: Option<&str>,
    transcript_path: &Path,
    paths: &Paths,
) -> Result<HandoffRunResult, String> {
    let started = std::time::Instant::now();
    let outgoing = paths.data.join("handoffs/outgoing");
    std::fs::create_dir_all(&outgoing).map_err(|error| error.to_string())?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let temporary = tempfile::tempdir_in(&outgoing).map_err(|error| error.to_string())?;
    let package = temporary
        .path()
        .join(format!("handoff-{}.hlhandoff", &id[..8]));
    let mut transcript = std::fs::File::open(transcript_path).map_err(|error| error.to_string())?;
    let summary = hl_engine::handoff::create(
        cwd,
        &package,
        hl_engine::handoff::CreateOptions {
            full_history: false,
            include_ignored: false,
            transcript: Some(hl_engine::handoff::TranscriptInput {
                title: title.to_owned(),
                provider: provider.map(str::to_owned),
                native_id: native_id.map(str::to_owned),
                reader: &mut transcript,
            }),
        },
    )?;
    #[cfg(unix)]
    std::fs::set_permissions(&package, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())?;

    if matches!(node, "local" | "localhost") {
        let target = paths
            .data
            .join("handoffs/worktrees")
            .join(&summary.manifest.id);
        let restored = hl_engine::handoff::restore(
            &package,
            &hl_engine::handoff::RestoreOptions {
                target: target.clone(),
                repository: None,
                cache_dir: paths.data.join("handoffs/repositories"),
                transcript_dir: paths.data.join("handoffs/transcripts"),
                force: false,
            },
        )?;
        let local_import = restored
            .transcript
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map(|content| {
                let (imported_title, _, events) =
                    crate::transcript::Transcript::from_jsonl(&content);
                (
                    imported_title.unwrap_or_else(|| title.to_owned()),
                    target.clone(),
                    events,
                )
            })
            .ok_or_else(|| {
                format!(
                    "handoff restored at {}, but its transcript could not be imported",
                    target.display()
                )
            })?;
        return Ok(HandoffRunResult {
            message: format!(
                "Handoff restored locally at {} on branch {} ({} transferred in {} ms).",
                target.display(),
                restored.branch,
                format_transfer_size(summary.package_bytes),
                started.elapsed().as_millis()
            ),
            local_import: Some(local_import),
        });
    }

    let endpoint = hosts::resolve(paths, node).map_err(|error| error.to_string())?;
    let (destination, port) = hl_mux::client::ssh_endpoint_target(&endpoint.endpoint)
        .map_err(|error| error.to_string())?;
    let input = std::fs::File::open(&package).map_err(|error| error.to_string())?;
    let remote_command = "if command -v hl-handoff >/dev/null 2>&1; then hl-handoff receive --json; elif test -x \"$HOME/.local/bin/hl-handoff\"; then \"$HOME/.local/bin/hl-handoff\" receive --json; elif test -x /opt/homebrew/bin/hl-handoff; then /opt/homebrew/bin/hl-handoff receive --json; elif command -v hyperlattice >/dev/null 2>&1; then hyperlattice handoff receive --json; elif test -x \"$HOME/.local/bin/hyperlattice\"; then \"$HOME/.local/bin/hyperlattice\" handoff receive --json; elif test -x /opt/homebrew/bin/hyperlattice; then /opt/homebrew/bin/hyperlattice handoff receive --json; else echo 'hyperlattice is not installed on the receiving node' >&2; exit 127; fi";
    let mut command = hl_engine::process::blocking_command("ssh");
    command
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=10")
        .arg("-o")
        .arg("ServerAliveInterval=15")
        .arg("-o")
        .arg("ServerAliveCountMax=2");
    if let Some(port) = port {
        command.arg("-p").arg(port);
    }
    command
        .arg(destination)
        .arg(remote_command)
        .stdin(Stdio::from(input))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command
        .output()
        .map_err(|error| format!("could not connect to {node}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "remote handoff failed on {node}: {}",
            compact_handoff_output(&String::from_utf8_lossy(&output.stderr))
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = serde_json::from_str::<serde_json::Value>(stdout.trim())
        .ok()
        .and_then(|value| {
            value
                .get("worktree")
                .and_then(|worktree| worktree.as_str())
                .map(|worktree| format!(" at {worktree}"))
        })
        .unwrap_or_else(|| format!(": {}", compact_handoff_output(&stdout)));
    Ok(HandoffRunResult {
        message: format!(
            "Handoff transferred to {node}{detail} ({} in {} ms).",
            format_transfer_size(summary.package_bytes),
            started.elapsed().as_millis()
        ),
        local_import: None,
    })
}

fn read_import_file(path: &Path, limit: u64) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("session imports are limited to {limit} bytes"),
        ));
    }
    String::from_utf8(bytes).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "session imports must be UTF-8 JSONL",
        )
    })
}

fn run_inline_shell(cwd: &Path, command: &str) -> (String, Option<i32>) {
    run_inline_shell_bounded(cwd, command, INLINE_SHELL_TIMEOUT)
}

struct OutputCapture {
    bytes: Vec<u8>,
    truncated: bool,
}

struct PipeCapture {
    output: Arc<Mutex<OutputCapture>>,
    done: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl PipeCapture {
    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn output_capture() -> (Arc<Mutex<OutputCapture>>, Arc<AtomicBool>, Arc<AtomicBool>) {
    (
        Arc::new(Mutex::new(OutputCapture {
            bytes: Vec::new(),
            truncated: false,
        })),
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    )
}

fn append_capture(capture: &Arc<Mutex<OutputCapture>>, chunk: &[u8], count: usize) {
    if let Ok(mut capture) = capture.lock() {
        let room = INLINE_SHELL_OUTPUT_LIMIT.saturating_sub(capture.bytes.len());
        capture.bytes.extend_from_slice(&chunk[..count.min(room)]);
        capture.truncated |= count > room;
    }
}

#[cfg(unix)]
fn capture_output(pipe: impl Read + AsFd + Send + 'static) -> PipeCapture {
    let (capture, done, stop) = output_capture();
    let writer = Arc::clone(&capture);
    let finished = Arc::clone(&done);
    let stopping = Arc::clone(&stop);
    thread::spawn(move || {
        let mut pipe = pipe;
        let mut chunk = [0; 8192];
        loop {
            if stopping.load(Ordering::SeqCst) {
                break;
            }
            let mut fds = [rustix::event::PollFd::new(
                &pipe,
                rustix::event::PollFlags::IN | rustix::event::PollFlags::HUP,
            )];
            let wait = rustix::event::Timespec {
                tv_sec: 0,
                tv_nsec: 20_000_000,
            };
            match rustix::event::poll(&mut fds, Some(&wait)) {
                Ok(0) => continue,
                Ok(_) => match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => append_capture(&writer, &chunk, count),
                },
                Err(rustix::io::Errno::INTR) => continue,
                Err(_) => break,
            }
        }
        finished.store(true, Ordering::SeqCst);
    });
    PipeCapture {
        output: capture,
        done,
        stop,
    }
}

#[cfg(not(unix))]
fn capture_output(pipe: impl Read + Send + 'static) -> PipeCapture {
    let (capture, done, stop) = output_capture();
    let writer = Arc::clone(&capture);
    let finished = Arc::clone(&done);
    thread::spawn(move || {
        let mut pipe = pipe;
        let mut chunk = [0; IO_CHUNK_BYTES];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => append_capture(&writer, &chunk, count),
            }
        }
        finished.store(true, Ordering::SeqCst);
    });
    PipeCapture {
        output: capture,
        done,
        stop,
    }
}

fn captured_text(capture: &Arc<Mutex<OutputCapture>>) -> (String, bool) {
    let capture = capture.lock().unwrap();
    (
        String::from_utf8_lossy(&capture.bytes).into_owned(),
        capture.truncated,
    )
}

fn truncate_text(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
}

fn spawn_inline_shell(cmd: std::process::Command) -> io::Result<Box<dyn ChildWrapper>> {
    #[cfg(not(windows))]
    let mut cmd = cmd;
    #[cfg(windows)]
    {
        let mut wrapped = process_wrap::std::CommandWrap::from(cmd);
        wrapped.wrap(process_wrap::std::JobObject);
        wrapped.spawn()
    }
    #[cfg(not(windows))]
    {
        cmd.spawn()
            .map(|child| Box::new(child) as Box<dyn ChildWrapper>)
    }
}

fn kill_inline_shell(child: &mut dyn ChildWrapper, shell_exited: bool) {
    #[cfg(unix)]
    {
        if let Some(pid) = i32::try_from(child.id())
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        if !shell_exited {
            let _ = child.start_kill();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = shell_exited;
        let _ = child.start_kill();
    }
}

fn run_inline_shell_bounded(
    cwd: &Path,
    command: &str,
    time_limit: Duration,
) -> (String, Option<i32>) {
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = std::process::Command::new("/bin/sh");
        c.args(["-c", command]);
        c
    };
    if cwd.is_dir() {
        cmd.current_dir(cwd);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match spawn_inline_shell(cmd) {
        Ok(child) => child,
        Err(err) => return (format!("Could not run command: {err}"), None),
    };
    let stdout_capture = child.stdout().take().map(capture_output);
    let stderr_capture = child.stderr().take().map(capture_output);
    let started = std::time::Instant::now();
    let mut timed_out = false;
    let mut status = None;
    let captures_done = |stdout_capture: &Option<PipeCapture>,
                         stderr_capture: &Option<PipeCapture>| {
        stdout_capture
            .as_ref()
            .map(|capture| capture.done.load(Ordering::SeqCst))
            .unwrap_or(true)
            && stderr_capture
                .as_ref()
                .map(|capture| capture.done.load(Ordering::SeqCst))
                .unwrap_or(true)
    };
    loop {
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(done)) => status = Some(done),
                Ok(None) => {}
                Err(err) => {
                    kill_inline_shell(child.as_mut(), false);
                    let _ = child.wait();
                    return (format!("Could not run command: {err}"), None);
                }
            }
        }
        if status.is_some() && captures_done(&stdout_capture, &stderr_capture) {
            break;
        }
        if started.elapsed() >= time_limit {
            timed_out = true;
            kill_inline_shell(child.as_mut(), status.is_some());
            if let Ok(done) = child.wait() {
                status = Some(done);
            }
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let drain_started = std::time::Instant::now();
    while !captures_done(&stdout_capture, &stderr_capture)
        && drain_started.elapsed() < Duration::from_millis(100)
    {
        thread::sleep(Duration::from_millis(1));
    }
    if let Some(capture) = &stdout_capture {
        capture.stop();
    }
    if let Some(capture) = &stderr_capture {
        capture.stop();
    }
    let (out, out_truncated) = stdout_capture
        .as_ref()
        .map(|capture| captured_text(&capture.output))
        .unwrap_or_default();
    let (err, err_truncated) = stderr_capture
        .as_ref()
        .map(|capture| captured_text(&capture.output))
        .unwrap_or_default();
    let mut text = out;
    if !err.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&err);
    }
    let truncated = out_truncated || err_truncated || text.len() > INLINE_SHELL_OUTPUT_LIMIT;
    if truncated {
        truncate_text(&mut text, INLINE_SHELL_OUTPUT_LIMIT);
        text.push_str("\n… output truncated");
    }
    if timed_out {
        text.push_str(&format!(
            "\n… command timed out after {}s",
            time_limit.as_secs_f64().ceil() as u64
        ));
    }
    (text, status.and_then(|status| status.code()))
}

fn create_prompt_file(initial: &str) -> Result<tempfile::TempPath, String> {
    let mut file = tempfile::Builder::new()
        .prefix("hyperlattice-prompt-")
        .suffix(".md")
        .tempfile()
        .map_err(|err| format!("Could not create temp prompt file: {err}"))?;
    file.write_all(initial.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|err| format!("Could not write temp prompt file: {err}"))?;
    Ok(file.into_temp_path())
}

async fn edit_in_external_editor(
    terminal: &mut Terminal<BatchBackend<Stdout>>,
    input: &mpsc::UnboundedSender<InputControl>,
    initial: &str,
) -> Result<Option<String>, String> {
    let path = create_prompt_file(initial)?;
    let editor = std::env::var_os("VISUAL")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("EDITOR").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_else(|| executable(if cfg!(windows) { "notepad" } else { "vi" }));
    let (done, paused) = tokio::sync::oneshot::channel();
    if input.send(InputControl::Pause(done)).is_ok() {
        let _ = paused.await;
    }
    restore_terminal();
    let status = tokio::process::Command::new(&editor)
        .arg(&path)
        .status()
        .await;
    let entered = enter_modes().and_then(|()| terminal.clear());
    let _ = input.send(InputControl::Resume);
    let content = std::fs::read_to_string(&path).ok();
    let _ = std::fs::remove_file(&path);
    entered.map_err(|error| format!("Could not restore the screen: {error}"))?;
    match status {
        Ok(status) if status.success() => Ok(content),
        Ok(_) => Ok(None),
        Err(error) => Err(format!(
            "Could not launch editor {}: {error}",
            editor.display()
        )),
    }
}

fn notify_watch_stopped(actions: &ActionSender, reason: &str) {
    let _ = actions.send(Action::Notify(Notice {
        level: NoticeLevel::Info,
        text: format!("Stopped watching the pull request: {reason}."),
    }));
}

fn run_pull_request_action(
    gh: &Path,
    cwd: &Path,
    args: &[&str],
    success: &str,
    actions: &ActionSender,
) {
    if !cwd.is_dir() {
        let _ = actions.send(Action::Notify(Notice {
            level: NoticeLevel::Warning,
            text: format!("Working directory does not exist: {}", cwd.display()),
        }));
        return;
    }
    let mut command = hl_engine::process::blocking_command(gh);
    command
        .current_dir(cwd)
        .arg("pr")
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .stdin(std::process::Stdio::null());
    match command.output() {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let text = stdout
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or(success)
                .to_owned();
            let _ = actions.send(Action::Notify(Notice {
                level: NoticeLevel::Success,
                text,
            }));
        }
        Ok(output) => {
            let message = String::from_utf8_lossy(&output.stderr);
            let message = message
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("GitHub rejected the pull request action");
            let _ = actions.send(Action::Notify(Notice {
                level: NoticeLevel::Warning,
                text: message.to_owned(),
            }));
        }
        Err(error) => {
            let _ = actions.send(Action::Notify(Notice {
                level: NoticeLevel::Error,
                text: format!("Could not run gh: {error}"),
            }));
        }
    }
}

fn run_git_action(git_action: GitAction, actions: &ActionSender) {
    let notify = |level, text: String| {
        let _ = actions.send(Action::Notify(Notice { level, text }));
    };
    match git_action {
        GitAction::ListBranches { session, cwd } => {
            let current = git_command(&cwd)
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned());
            let list = git_command(&cwd)
                .args(["branch", "--format=%(refname:short)"])
                .output();
            match list {
                Ok(out) if out.status.success() => {
                    let branches: Vec<String> = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let _ = actions.send(Action::GitBranches {
                        session,
                        cwd,
                        current,
                        branches,
                    });
                }
                Ok(out) => notify(NoticeLevel::Warning, git_error(&out)),
                Err(err) => notify(NoticeLevel::Error, format!("Could not run git: {err}")),
            }
        }
        GitAction::CheckoutBranch {
            session,
            cwd,
            branch,
            create,
        } => {
            let mut cmd = git_command(&cwd);
            if create {
                cmd.args(["checkout", "-b", &branch]);
            } else {
                cmd.args(["checkout", &branch]);
            }
            match cmd.output() {
                Ok(out) if out.status.success() => {
                    let _ = actions.send(Action::GitBranchChanged { session, branch });
                }
                Ok(out) => notify(NoticeLevel::Warning, git_error(&out)),
                Err(err) => notify(NoticeLevel::Error, format!("Could not run git: {err}")),
            }
        }
        GitAction::Commit { cwd, message } => {
            match git_command(&cwd).args(["commit", "-m", &message]).output() {
                Ok(out) if out.status.success() => {
                    notify(NoticeLevel::Success, "Committed staged changes.".into());
                }
                Ok(out) => notify(NoticeLevel::Warning, git_error(&out)),
                Err(err) => notify(NoticeLevel::Error, format!("Could not commit: {err}")),
            }
        }
        GitAction::Pull { cwd } => match git_command(&cwd)
            .args(["pull", "--ff-only", "--no-rebase"])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
        {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let text = if stdout.contains("Already up to date") {
                    "Already up to date.".into()
                } else {
                    "Pulled latest changes.".into()
                };
                notify(NoticeLevel::Success, text);
            }
            Ok(out) => notify(NoticeLevel::Warning, git_error(&out)),
            Err(err) => notify(NoticeLevel::Error, format!("Could not pull: {err}")),
        },
        GitAction::Push { cwd } => match git_command(&cwd).args(["push"]).output() {
            Ok(out) if out.status.success() => {
                notify(NoticeLevel::Success, "Pushed branch to remote.".into());
            }
            Ok(out) => notify(NoticeLevel::Warning, git_error(&out)),
            Err(err) => notify(NoticeLevel::Error, format!("Could not push: {err}")),
        },
        GitAction::FinishWorktree {
            session,
            cwd,
            root,
            branch,
        } => {
            let status = git_command(&cwd)
                .args(["status", "--porcelain", "--untracked-files=all"])
                .output();
            match status {
                Ok(out) if out.status.success() && out.stdout.is_empty() => {}
                Ok(out) if out.status.success() => {
                    notify(
                        NoticeLevel::Warning,
                        "Worktree has uncommitted or untracked files; commit, stash, or remove them first.".into(),
                    );
                    return;
                }
                Ok(out) => {
                    notify(NoticeLevel::Warning, git_error(&out));
                    return;
                }
                Err(err) => {
                    notify(
                        NoticeLevel::Error,
                        format!("Could not inspect the worktree: {err}"),
                    );
                    return;
                }
            }
            let attached = git_command(&cwd)
                .args(["symbolic-ref", "-q", "HEAD"])
                .output();
            match attached {
                Ok(out) if out.status.success() => {}
                Ok(_) => {
                    notify(
                        NoticeLevel::Warning,
                        "Worktree HEAD is detached; attach it to a branch before cleanup.".into(),
                    );
                    return;
                }
                Err(err) => {
                    notify(
                        NoticeLevel::Error,
                        format!("Could not inspect the worktree HEAD: {err}"),
                    );
                    return;
                }
            }
            let merged = git_command(&root)
                .args(["merge-base", "--is-ancestor", &branch, "HEAD"])
                .output();
            match merged {
                Ok(out) if out.status.success() => {}
                Ok(out) if out.status.code() == Some(1) => {
                    notify(
                        NoticeLevel::Warning,
                        format!(
                            "Branch {branch} is not merged into the main checkout; merge it or create a PR first."
                        ),
                    );
                    return;
                }
                Ok(out) => {
                    notify(NoticeLevel::Warning, git_error(&out));
                    return;
                }
                Err(err) => {
                    notify(
                        NoticeLevel::Error,
                        format!("Could not inspect the worktree branch: {err}"),
                    );
                    return;
                }
            }
            let force_after_submodule_validation =
                match hl_engine::worktree::prepare_for_removal(&cwd) {
                    Ok(force) => force,
                    Err(error) => {
                        notify(NoticeLevel::Warning, error);
                        return;
                    }
                };
            let final_status = git_command(&cwd)
                .args(["status", "--porcelain", "--untracked-files=all"])
                .output();
            match final_status {
                Ok(out) if out.status.success() && out.stdout.is_empty() => {}
                Ok(out) if out.status.success() => {
                    notify(
                        NoticeLevel::Warning,
                        "Worktree changed while cleanup was being prepared; commit, stash, or remove the new files first.".into(),
                    );
                    return;
                }
                Ok(out) => {
                    notify(NoticeLevel::Warning, git_error(&out));
                    return;
                }
                Err(err) => {
                    notify(
                        NoticeLevel::Error,
                        format!("Could not reinspect the worktree: {err}"),
                    );
                    return;
                }
            }
            let mut remove = git_command(&root);
            remove.args(["worktree", "remove"]);
            if force_after_submodule_validation {
                remove.arg("--force");
            }
            let removed = remove.arg(&cwd).output();
            match removed {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    notify(NoticeLevel::Warning, git_error(&out));
                    return;
                }
                Err(err) => {
                    notify(
                        NoticeLevel::Error,
                        format!("Could not remove the worktree: {err}"),
                    );
                    return;
                }
            }
            let branch_removed = git_command(&root).args(["branch", "-d", &branch]).output();
            match branch_removed {
                Ok(out) if out.status.success() => {
                    notify(
                        NoticeLevel::Success,
                        "Finished worktree and deleted its branch.".into(),
                    );
                }
                Ok(out) => notify(
                    NoticeLevel::Warning,
                    format!(
                        "Worktree removed, but the branch remains: {}",
                        git_error(&out)
                    ),
                ),
                Err(err) => notify(
                    NoticeLevel::Warning,
                    format!("Worktree removed, but the branch could not be deleted: {err}"),
                ),
            }
            let _ = actions.send(Action::WorktreeFinished { session });
        }
        GitAction::ApprovePr { cwd, target } => {
            let gh = executable("gh");
            let mut args = vec!["review"];
            if let Some(target) = target.as_deref() {
                args.push(target);
            }
            args.push("--approve");
            run_pull_request_action(&gh, &cwd, &args, "Pull request approved.", actions);
        }
        GitAction::MergePr {
            cwd,
            method,
            auto,
            target,
        } => {
            let gh = executable("gh");
            let method = format!("--{method}");
            let mut args = vec!["merge"];
            if let Some(target) = target.as_deref() {
                args.push(target);
            }
            args.push(method.as_str());
            if auto {
                args.push("--auto");
            }
            let success = if auto {
                "Pull request merge action completed."
            } else {
                "Pull request merge command completed."
            };
            run_pull_request_action(&gh, &cwd, &args, success, actions);
        }
        GitAction::DisableAutoMergePr { cwd, target } => {
            let gh = executable("gh");
            let mut args = vec!["merge"];
            if let Some(target) = target.as_deref() {
                args.push(target);
            }
            args.push("--disable-auto");
            run_pull_request_action(
                &gh,
                &cwd,
                &args,
                "Auto-merge disable requested; a pull request already in the merge queue must be removed there.",
                actions,
            );
        }
        GitAction::CreatePr { cwd, title } => {
            let gh = executable("gh");
            let output = std::process::Command::new(&gh)
                .current_dir(&cwd)
                .args(["pr", "create", "--title", &title, "--fill"])
                .output();
            match output {
                Ok(out) if out.status.success() => {
                    let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    notify(
                        NoticeLevel::Success,
                        if url.is_empty() {
                            "Pull request created.".into()
                        } else {
                            format!("PR created: {url}")
                        },
                    );
                }
                Ok(out) => {
                    let err = String::from_utf8_lossy(&out.stderr);
                    notify(
                        NoticeLevel::Warning,
                        err.lines()
                            .next()
                            .unwrap_or("Could not create pull request.")
                            .to_owned(),
                    );
                }
                Err(err) => notify(NoticeLevel::Error, format!("Could not run gh: {err}")),
            }
        }
    }
}

fn load_inspector(
    request: &inspector::Request,
    config_dir: &Path,
    data_dir: &Path,
) -> inspector::Reply {
    let cwd = request.cwd.as_deref();
    match request.tab {
        inspector::Tab::Skills => inspector::Reply::Skills(discover_skills(cwd)),
        inspector::Tab::Memory => inspector::Reply::Memory(discover_memory(cwd)),
        inspector::Tab::Hooks => inspector::Reply::Hooks(discover_hooks(cwd)),
        inspector::Tab::Plugins => inspector::Reply::Plugins(discover_plugins(cwd)),
        inspector::Tab::Permissions => inspector::Reply::Permissions(discover_permissions(cwd)),
        inspector::Tab::Doctor => inspector::Reply::Doctor(run_doctor(config_dir, data_dir)),
        inspector::Tab::Scripts => inspector::Reply::Scripts(discover_scripts(cwd)),
        inspector::Tab::Context | inspector::Tab::Mcp | inspector::Tab::Tasks => {
            inspector::Reply::Skills(Vec::new())
        }
    }
}

fn read_discovery_file(path: &Path) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(MAX_DISCOVERY_FILE_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_DISCOVERY_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "discovery file exceeded the size limit",
        ));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn discover_skills(cwd: Option<&Path>) -> Vec<inspector::SkillEntry> {
    let mut dirs_to_scan = Vec::new();
    if let Some(dir) = cwd {
        dirs_to_scan.push(dir.join(".devin").join("skills"));
        dirs_to_scan.push(dir.join(".claude").join("skills"));
        dirs_to_scan.push(dir.join(".agents").join("skills"));
    }
    if let Some(home) = dirs::home_dir() {
        dirs_to_scan.push(home.join(".claude").join("skills"));
        dirs_to_scan.push(home.join(".agents").join("skills"));
        dirs_to_scan.push(home.join(".codex").join("skills"));
    }
    let mut skills = Vec::new();
    for root in dirs_to_scan {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let skill_file = entry.path().join("SKILL.md");
            if !skill_file.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if skills
                .iter()
                .any(|item: &inspector::SkillEntry| item.name == name)
            {
                continue;
            }
            let description = read_discovery_file(&skill_file)
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find_map(|line| {
                            line.strip_prefix("description:")
                                .map(|val| val.trim().trim_matches('"').to_owned())
                        })
                        .or_else(|| {
                            text.lines()
                                .map(str::trim)
                                .find(|line| !line.is_empty() && !line.starts_with("---"))
                                .map(str::to_owned)
                        })
                })
                .unwrap_or_default();
            skills.push(inspector::SkillEntry {
                name,
                description,
                path: Some(skill_file),
            });
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills
}

fn discover_memory(cwd: Option<&Path>) -> Vec<inspector::MemoryEntry> {
    let mut candidates = Vec::new();
    if let Some(dir) = cwd {
        for rel in [
            "AGENTS.md",
            "CLAUDE.md",
            "CLAUDE.local.md",
            ".claude/CLAUDE.md",
            "MEMORY.md",
        ] {
            candidates.push((rel.to_owned(), dir.join(rel)));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push((
            "~/.claude/CLAUDE.md".into(),
            home.join(".claude").join("CLAUDE.md"),
        ));
        candidates.push((
            "~/.codex/AGENTS.md".into(),
            home.join(".codex").join("AGENTS.md"),
        ));
    }
    let mut entries = Vec::new();
    for (label, path) in candidates {
        let Ok(text) = read_discovery_file(&path) else {
            continue;
        };
        let preview = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .chars()
            .take(64)
            .collect();
        entries.push(inspector::MemoryEntry {
            label,
            bytes: text.len(),
            preview,
            path,
        });
    }
    entries
}

fn settings_files(cwd: Option<&Path>) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    if let Some(dir) = cwd {
        files.push(("project".into(), dir.join(".claude").join("settings.json")));
        files.push((
            "local".into(),
            dir.join(".claude").join("settings.local.json"),
        ));
    }
    if let Some(home) = dirs::home_dir() {
        files.push(("user".into(), home.join(".claude").join("settings.json")));
    }
    files
}

fn discover_hooks(cwd: Option<&Path>) -> Vec<inspector::HookEntry> {
    let mut hooks = Vec::new();
    for (source, path) in settings_files(cwd) {
        let Ok(text) = read_discovery_file(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(map) = value.get("hooks").and_then(|v| v.as_object()) else {
            continue;
        };
        for (event, entries) in map {
            let Some(list) = entries.as_array() else {
                continue;
            };
            for item in list {
                let matcher = item
                    .get("matcher")
                    .and_then(|v| v.as_str())
                    .unwrap_or("*")
                    .to_owned();
                if let Some(inner) = item.get("hooks").and_then(|v| v.as_array()) {
                    for hook in inner {
                        let command = hook
                            .get("command")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        hooks.push(inspector::HookEntry {
                            event: event.clone(),
                            matcher: matcher.clone(),
                            command,
                            source: source.clone(),
                        });
                    }
                } else if let Some(command) = item.get("command").and_then(|v| v.as_str()) {
                    hooks.push(inspector::HookEntry {
                        event: event.clone(),
                        matcher: matcher.clone(),
                        command: command.to_owned(),
                        source: source.clone(),
                    });
                }
            }
        }
    }
    hooks
}

fn discover_plugins(cwd: Option<&Path>) -> Vec<inspector::PluginEntry> {
    let mut plugins = Vec::new();
    for (source, path) in settings_files(cwd) {
        let Ok(text) = read_discovery_file(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(enabled) = value.get("enabledPlugins").and_then(|v| v.as_object()) {
            for (name, on) in enabled {
                plugins.push(inspector::PluginEntry {
                    name: name.clone(),
                    state: if on.as_bool().unwrap_or(false) {
                        "enabled".into()
                    } else {
                        "disabled".into()
                    },
                    source: source.clone(),
                });
            }
        }
    }
    if let Some(home) = dirs::home_dir()
        && let Ok(entries) = std::fs::read_dir(home.join(".claude").join("plugins"))
    {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !plugins.iter().any(|p| p.name == name) {
                plugins.push(inspector::PluginEntry {
                    name,
                    state: "installed".into(),
                    source: "~/.claude/plugins".into(),
                });
            }
        }
    }
    plugins
}

fn discover_permissions(cwd: Option<&Path>) -> Vec<String> {
    let mut rules = Vec::new();
    for (source, path) in settings_files(cwd) {
        let Ok(text) = read_discovery_file(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(perms) = value.get("permissions").and_then(|v| v.as_object()) else {
            continue;
        };
        for kind in ["allow", "ask", "deny"] {
            if let Some(list) = perms.get(kind).and_then(|v| v.as_array()) {
                for item in list.iter().filter_map(|v| v.as_str()) {
                    rules.push(format!("[{kind}] {item} ({source})"));
                }
            }
        }
    }
    rules
}

fn run_doctor(config_dir: &Path, data_dir: &Path) -> Vec<inspector::DoctorCheck> {
    let mut checks = Vec::new();
    for tool in ["claude", "codex", "devin", "git", "gh"] {
        let bin = executable(tool);
        let out = hl_engine::process::blocking_command(&bin)
            .arg("--version")
            .output();
        match out {
            Ok(output) if output.status.success() => {
                let ver = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .next()
                    .unwrap_or("installed")
                    .trim()
                    .to_owned();
                checks.push(inspector::DoctorCheck {
                    name: tool.into(),
                    ok: true,
                    detail: ver,
                });
            }
            _ => checks.push(inspector::DoctorCheck {
                name: tool.into(),
                ok: false,
                detail: "not found on PATH".into(),
            }),
        }
    }
    checks.push(inspector::DoctorCheck {
        name: "true-color".into(),
        ok: terminal_color_depth() == ColorDepth::TrueColor,
        detail: match terminal_color_depth() {
            ColorDepth::TrueColor => "24-bit color enabled".into(),
            ColorDepth::Indexed => "256-color fallback".into(),
            ColorDepth::Basic => "16-color fallback".into(),
        },
    });
    checks.push(inspector::DoctorCheck {
        name: "config-dir".into(),
        ok: config_dir.exists() || config_dir.parent().is_some_and(Path::exists),
        detail: config_dir.display().to_string(),
    });
    checks.push(inspector::DoctorCheck {
        name: "data-dir".into(),
        ok: data_dir.exists() || data_dir.parent().is_some_and(Path::exists),
        detail: data_dir.display().to_string(),
    });
    checks
}

fn discover_scripts(cwd: Option<&Path>) -> Vec<inspector::ScriptEntry> {
    let Some(dir) = cwd else {
        return Vec::new();
    };
    let mut scripts = Vec::new();
    if let Ok(text) = read_discovery_file(&dir.join(".hyperlattice.toml"))
        && let Ok(table) = text.parse::<toml::Table>()
        && let Some(map) = table.get("scripts").and_then(|v| v.as_table())
    {
        for (name, val) in map {
            let (cmd, timeout_secs) = if let Some(cmd) = val.as_str() {
                (Some(cmd), None)
            } else if let Some(table) = val.as_table() {
                (
                    table.get("command").and_then(|cmd| cmd.as_str()),
                    table
                        .get("timeout_secs")
                        .and_then(|secs| secs.as_integer())
                        .and_then(|secs| u64::try_from(secs).ok())
                        .filter(|secs| *secs > 0),
                )
            } else {
                (None, None)
            };
            if let Some(cmd) = cmd {
                scripts.push(inspector::ScriptEntry {
                    name: name.clone(),
                    command: cmd.to_owned(),
                    source: ".hyperlattice.toml".into(),
                    timeout_secs,
                });
            }
        }
    }
    if let Ok(text) = read_discovery_file(&dir.join("package.json"))
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(map) = value.get("scripts").and_then(|v| v.as_object())
    {
        for (name, _val) in map {
            scripts.push(inspector::ScriptEntry {
                name: name.clone(),
                command: format!("npm run {name}"),
                source: "package.json".into(),
                timeout_secs: None,
            });
        }
    }
    if dir.join("Cargo.toml").is_file() {
        for (name, cmd) in [
            ("test", "cargo test --workspace"),
            ("check", "cargo check --workspace"),
            (
                "clippy",
                "cargo clippy --workspace --all-targets -- -D warnings",
            ),
            ("fmt", "cargo fmt --all"),
        ] {
            if !scripts.iter().any(|s| s.name == name) {
                scripts.push(inspector::ScriptEntry {
                    name: name.into(),
                    command: cmd.into(),
                    source: "Cargo.toml".into(),
                    timeout_secs: None,
                });
            }
        }
    }
    if let Ok(text) = read_discovery_file(&dir.join("Makefile")) {
        for line in text.lines() {
            if let Some((target, _)) = line.split_once(':')
                && !target.starts_with('.')
                && !target.contains(char::is_whitespace)
                && !target.is_empty()
                && !scripts.iter().any(|s| s.name == target)
            {
                scripts.push(inspector::ScriptEntry {
                    name: target.to_owned(),
                    command: format!("make {target}"),
                    source: "Makefile".into(),
                    timeout_secs: None,
                });
            }
        }
    }
    scripts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell_flow::SHELL_OUTPUT_CREDIT;
    use crate::testing;
    use chrono::Duration;

    #[test]
    fn restore_tab_boundaries_group_same_tab_shells_and_legacy_entries() {
        let shell = |tab| shell::RestoredShell {
            cwd: None,
            host: None,
            label: None,
            manual_label: false,
            mux_session: None,
            mux_pane: None,
            tab,
            new_tab: false,
            active_in_tab: false,
            active_tab: false,
            tab_zoomed: false,
            scrollback_offset: 0,
            scrollback_rows: 0,
            scrollback_generation: 0,
            scrollback_anchor: Vec::new(),
            defer_layout: false,
        };
        let marked = mark_restore_tab_boundaries(vec![
            shell(Some(0)),
            shell(Some(0)),
            shell(Some(2)),
            shell(None),
        ]);
        assert_eq!(
            marked.iter().map(|shell| shell.new_tab).collect::<Vec<_>>(),
            vec![true, false, true, true]
        );
    }

    #[test]
    fn restore_order_preserves_tabs_and_marks_the_active_tab() {
        let shell = |label: &str, tab, active_in_tab, active_tab| shell::RestoredShell {
            cwd: None,
            host: None,
            label: Some(label.into()),
            manual_label: false,
            mux_session: None,
            mux_pane: None,
            tab: Some(tab),
            new_tab: false,
            active_in_tab,
            active_tab,
            tab_zoomed: false,
            scrollback_offset: 0,
            scrollback_rows: 0,
            scrollback_generation: 0,
            scrollback_anchor: Vec::new(),
            defer_layout: false,
        };
        let (ordered, active_tab) = order_restored_shells(vec![
            shell("first-tab-background", 0, false, false),
            shell("first-tab-active", 0, true, true),
            shell("second-tab-background", 1, false, false),
            shell("second-tab-active", 1, true, false),
        ]);
        assert_eq!(
            ordered
                .iter()
                .map(|shell| shell.label.as_deref().unwrap())
                .collect::<Vec<_>>(),
            vec![
                "first-tab-background",
                "first-tab-active",
                "second-tab-background",
                "second-tab-active"
            ]
        );
        assert_eq!(active_tab, Some(0));
    }

    #[test]
    fn restore_tab_splits_follow_compressed_restored_tabs() {
        let shell = |tab, new_tab| shell::RestoredShell {
            cwd: None,
            host: None,
            label: None,
            manual_label: false,
            mux_session: None,
            mux_pane: None,
            tab: Some(tab),
            new_tab,
            active_in_tab: false,
            active_tab: false,
            tab_zoomed: false,
            scrollback_offset: 0,
            scrollback_rows: 0,
            scrollback_generation: 0,
            scrollback_anchor: Vec::new(),
            defer_layout: false,
        };
        let restored = vec![shell(3, true), shell(3, false), shell(7, true)];
        let split = shell::RestoredSplit::Leaf(0);
        let mapped = restore_tab_splits(&restored, vec![(7, split.clone()), (3, split)], 4);
        assert_eq!(
            mapped
                .iter()
                .map(|restored| restored.tab)
                .collect::<Vec<_>>(),
            vec![5, 4]
        );
    }

    #[test]
    fn shell_layout_restore_includes_live_remote_shells() {
        let task = |id, host: Option<&str>, ended| shell::ShellTask {
            id,
            label: format!("Shell {id}"),
            manual_label: false,
            ended,
            cwd: Some(PathBuf::from(format!("/tmp/{id}"))),
            host: host.map(str::to_owned),
            mux_session: None,
            mux_pane: None,
            tab: 0,
            active_in_tab: false,
            active_tab: false,
            tab_zoomed: false,
            scrollback_offset: 0,
            scrollback_rows: 0,
            scrollback_generation: 0,
            scrollback_anchor: Vec::new(),
        };
        let restored = restorable_shells(vec![
            task(1, None, false),
            task(2, Some("builder"), false),
            task(3, Some("builder@7f3a"), false),
            task(4, None, true),
        ]);
        assert_eq!(restored.len(), 3);
        assert_eq!(
            restored[0].cwd.as_deref(),
            Some(std::path::Path::new("/tmp/1"))
        );
        assert_eq!(restored[1].host.as_deref(), Some("builder"));
        assert_eq!(restored[2].host.as_deref(), Some("builder@7f3a"));
    }

    #[test]
    fn quit_cannot_save_over_queued_shell_restoration() {
        let mut state = testing::booted(80, 24);
        let mut saved = Some(SavedShellLayout {
            shells: Vec::new(),
            splits: Vec::new(),
            terminal_focus: true,
            bytes: Vec::new(),
        });
        let mut pending = VecDeque::new();
        assert!(!prepare_shell_restore(&state, &mut saved, &mut pending));
        assert!(saved.is_none());
        assert!(!pending.is_empty());
        assert!(!prepare_shell_restore(&state, &mut saved, &mut pending));
        while let Some(action) = pending.pop_front() {
            app::update(&mut state, action);
        }
        assert!(prepare_shell_restore(&state, &mut saved, &mut pending));
    }

    #[tokio::test]
    async fn unchanged_layout_retries_after_a_failed_write() {
        let state = testing::booted(80, 24);
        let expected = encode_current_shell_layout(&state).unwrap();
        for retry_before_exit in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths {
                config: dir.path().join("config"),
                data: dir.path().join("data"),
            };
            let path = shell_layout_path(&paths).unwrap();
            std::fs::write(&paths.data, b"block directory creation").unwrap();
            let mut persister = ShellLayoutPersister::new(None);
            persister.maybe_persist(&paths, &state, true);
            persister.last_write_ok.changed().await.unwrap();
            assert!(!*persister.last_write_ok.borrow());
            std::fs::remove_file(&paths.data).unwrap();

            if retry_before_exit {
                persister.maybe_persist(&paths, &state, true);
                tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    persister.last_write_ok.changed(),
                )
                .await
                .unwrap()
                .unwrap();
                assert_eq!(std::fs::read(&path).unwrap(), expected);
            }
            persister.flush_sync(&paths, &state).await;
            assert_eq!(std::fs::read(path).unwrap(), expected);
        }
    }

    #[test]
    fn shell_layout_round_trips_exact_mux_identity_and_legacy_entries() {
        let restored = shell::RestoredShell {
            cwd: Some(PathBuf::from("/tmp/project")),
            host: Some("builder".into()),
            label: Some("Shell 1".into()),
            manual_label: true,
            mux_session: Some("session:00000000-0000-0000-0000-000000000001".into()),
            mux_pane: Some("pane:00000000-0000-0000-0000-000000000002".into()),
            tab: Some(0),
            new_tab: false,
            active_in_tab: false,
            active_tab: false,
            tab_zoomed: false,
            scrollback_offset: 7,
            scrollback_rows: 42,
            scrollback_generation: 1_234,
            scrollback_anchor: vec![11, 12, 13],
            defer_layout: false,
        };
        let split = shell::RestoredSplit::Pair {
            axis: shell::RestoredSplitAxis::Columns,
            first: Box::new(shell::RestoredSplit::Leaf(0)),
            second: Box::new(shell::RestoredSplit::Leaf(1)),
            first_weight: 2,
            second_weight: 1,
        };
        let bytes =
            encode_shell_layout(std::slice::from_ref(&restored), &[(0, split.clone())], true)
                .unwrap();
        let (decoded_shells, decoded_splits, terminal_focus) = decode_shell_layout(&bytes);
        assert_eq!(decoded_shells, vec![restored]);
        assert_eq!(decoded_splits, vec![(0, split)]);
        assert!(terminal_focus);

        let legacy = br#"{"shells":["/tmp/one",null]}"#;
        let (decoded, decoded_splits, terminal_focus) = decode_shell_layout(legacy);
        assert_eq!(decoded.len(), 2);
        assert!(decoded_splits.is_empty());
        assert!(terminal_focus);
        assert_eq!(
            decoded[0].cwd.as_deref(),
            Some(std::path::Path::new("/tmp/one"))
        );
        assert_eq!(decoded[0].host, None);
        assert_eq!(decoded[0].scrollback_offset, 0);
        assert_eq!(decoded[0].scrollback_rows, 0);
        assert_eq!(decoded[0].scrollback_generation, 0);
        assert_eq!(decoded[1].cwd, None);

        let malformed =
            br#"{"shells":[{"mux_session":"session:not-an-id","mux_pane":"pane:not-an-id"}]}"#;
        let (decoded, _, _) = decode_shell_layout(malformed);
        assert_eq!(decoded[0].mux_session, None);
        assert_eq!(decoded[0].mux_pane, None);
    }

    #[cfg(unix)]
    #[test]
    fn capture_threads_stop_while_pipe_writers_remain_open() {
        let (reader, _writer) = std::io::pipe().unwrap();
        let capture = capture_output(reader);
        capture.stop();
        for _ in 0..100 {
            if capture.done.load(Ordering::SeqCst) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(capture.done.load(Ordering::SeqCst));
    }

    #[test]
    fn import_reads_are_bounded_and_utf8_checked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        std::fs::write(&path, "abc").unwrap();
        assert_eq!(read_import_file(&path, 3).unwrap(), "abc");
        assert!(read_import_file(&path, 2).is_err());
        std::fs::write(&path, [0xff]).unwrap();
        assert!(read_import_file(&path, 3).is_err());
    }

    #[test]
    fn large_paste_preparation_writes_exact_private_text_and_attaches_it() {
        let state = testing::booted(80, 24);
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        let (actions, _rx) = tokio::sync::mpsc::unbounded_channel();
        let text = format!("{}\r\naccented café end", "x".repeat(32 * 1024));
        let action = prepare_large_paste(&state, Action::Paste(text.clone()), &paths, &actions);
        let Action::Composer(composer::Msg::LargePaste { path, bytes }) = action else {
            panic!("large paste becomes an attachment");
        };
        assert_eq!(bytes, text.len());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
    }

    #[test]
    fn inline_paste_preparation_bypasses_the_file_attachment() {
        let mut state = testing::booted(80, 24);
        assert_eq!(
            app::update(
                &mut state,
                Action::Command(crate::commands::Command::new("composer.pasteInline")),
            ),
            vec![Effect::ReadClipboardInline]
        );
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        let (actions, _rx) = tokio::sync::mpsc::unbounded_channel();
        let text = "x".repeat(32 * 1024);
        let action = prepare_large_paste(
            &state,
            Action::InlineClipboard(clipboard::Clip::Text(text.clone())),
            &paths,
            &actions,
        );
        assert!(matches!(action, Action::Paste(pasted) if pasted == text));
        assert!(!paths.data.join("pasted-text").exists());
    }

    #[test]
    fn a_failed_large_paste_write_falls_back_inline_without_retrying_the_write() {
        let state = testing::booted(80, 24);
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("data");
        std::fs::write(&blocker, "not a directory").unwrap();
        let paths = Paths {
            config: dir.path().join("config"),
            data: blocker,
        };
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let text = "x".repeat(32 * 1024);
        let action = prepare_large_paste(&state, Action::Paste(text.clone()), &paths, &actions);
        assert!(matches!(action, Action::PasteInline(ref pasted) if *pasted == text));
        assert!(matches!(
            rx.try_recv(),
            Ok(Action::Notify(Notice {
                level: NoticeLevel::Warning,
                ..
            }))
        ));
        assert!(rx.try_recv().is_err());

        let reprocessed = prepare_large_paste(&state, action, &paths, &actions);
        assert!(matches!(reprocessed, Action::PasteInline(pasted) if pasted == text));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pure_mouse_motion_does_not_invalidate_frames() {
        let state = testing::booted(80, 24);
        let mouse = |kind| ratatui::crossterm::event::MouseEvent {
            kind,
            column: 10,
            row: 10,
            modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
        };
        assert!(!needs_redraw(
            &state,
            &Action::Mouse(mouse(MouseEventKind::Moved))
        ));
        assert!(needs_redraw(
            &state,
            &Action::Mouse(mouse(MouseEventKind::ScrollUp))
        ));
    }

    #[test]
    fn idle_ticks_within_the_same_minute_do_not_redraw() {
        let mut state = testing::booted(80, 24);
        state.model.status.set_all(hl_core::SessionStatus::Idle);
        let now = testing::now();
        state.model.now = now;
        assert!(!needs_redraw(
            &state,
            &Action::Tick(now + Duration::milliseconds(200))
        ));
        assert!(needs_redraw(
            &state,
            &Action::Tick(now + Duration::minutes(1))
        ));
    }

    #[test]
    fn imminent_snooze_deadlines_make_idle_ticks_significant() {
        let mut state = testing::booted(80, 24);
        state.model.status.set_all(hl_core::SessionStatus::Idle);
        let now = testing::now();
        state.model.now = now;
        let session = state.model.active.unwrap();
        sidebar::snooze(
            &mut state.sidebar,
            &state.model,
            session,
            Some(now + Duration::milliseconds(300)),
        );
        assert!(needs_redraw(
            &state,
            &Action::Tick(now + Duration::milliseconds(100))
        ));
    }

    #[test]
    fn insignificant_idle_ticks_are_not_applied() {
        let mut state = testing::booted(80, 24);
        state.model.status.set_all(hl_core::SessionStatus::Idle);
        let now = testing::now();
        state.model.now = now;
        let mut effects = Vec::new();
        assert!(!apply_action(
            &mut state,
            Action::Tick(now + Duration::milliseconds(200)),
            &mut effects
        ));
        assert_eq!(state.model.now, now + Duration::milliseconds(200));
        assert!(effects.is_empty());
        assert!(apply_action(
            &mut state,
            Action::Tick(now + Duration::minutes(1)),
            &mut effects
        ));
        assert_eq!(state.model.now, now + Duration::minutes(1));
    }

    #[test]
    fn running_ticks_redraw_only_when_the_thinking_frame_changes() {
        let mut state = testing::booted(80, 24);
        let now = chrono::DateTime::from_timestamp_millis(800).unwrap();
        state.model.now = now;
        let session = state.model.active.unwrap();
        state
            .model
            .status
            .insert(session, hl_core::SessionStatus::Running);
        assert!(!needs_redraw(
            &state,
            &Action::Tick(now + Duration::milliseconds(200))
        ));
        assert!(needs_redraw(
            &state,
            &Action::Tick(now + Duration::milliseconds(400))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn inline_shell_times_out_instead_of_hanging() {
        let started = std::time::Instant::now();
        let (output, exit_code) = run_inline_shell_bounded(
            Path::new("."),
            "sleep 5",
            std::time::Duration::from_millis(50),
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(output.contains("command timed out"));
        assert_eq!(exit_code, None);
    }

    #[cfg(unix)]
    #[test]
    fn inline_shell_waits_for_background_output_until_the_deadline() {
        let (output, exit_code) = run_inline_shell_bounded(
            Path::new("."),
            "(sleep 0.1; echo late-output) &",
            std::time::Duration::from_secs(1),
        );
        assert!(output.contains("late-output"));
        assert!(!output.contains("timed out"));
        assert_eq!(exit_code, Some(0));

        let started = std::time::Instant::now();
        let (output, _) = run_inline_shell_bounded(
            Path::new("."),
            "sleep 5 &",
            std::time::Duration::from_millis(50),
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(output.contains("timed out"));
    }

    #[cfg(unix)]
    #[test]
    fn inline_shell_stdin_is_eof_instead_of_the_tui_terminal() {
        let started = std::time::Instant::now();
        let (output, exit_code) =
            run_inline_shell_bounded(Path::new("."), "cat", std::time::Duration::from_secs(1));
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
        assert!(!output.contains("timed out"));
        assert_eq!(exit_code, Some(0));
    }

    #[cfg(unix)]
    #[test]
    fn inline_shell_timeout_kills_its_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let command = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        run_inline_shell_bounded(
            Path::new("."),
            &command,
            std::time::Duration::from_millis(50),
        );
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let status = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&status.stdout);
        assert!(
            !status.status.success() || state.trim().is_empty() || state.trim().starts_with('Z'),
            "child process is still alive: {state:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn inline_shell_caps_output_before_the_command_finishes() {
        let (output, _) = run_inline_shell_bounded(
            Path::new("."),
            "yes hyperlattice-output-test | head -c 200000",
            std::time::Duration::from_secs(5),
        );
        assert!(output.contains("output truncated"));
        assert!(output.len() < INLINE_SHELL_OUTPUT_LIMIT + 128);
    }

    use hl_core::SessionId;

    #[test]
    fn adjacent_stream_deltas_coalesce() {
        let session = SessionId::random();
        let mut current = EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta("hello".into()),
        };
        let next = EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta(" world".into()),
        };
        assert!(merge_engine_event(&mut current, next).is_none());
        let EngineEvent::Agent {
            event: AgentEvent::TextDelta(text),
            ..
        } = &current
        else {
            panic!("text delta remains");
        };
        assert_eq!(text, "hello world");

        let other = EngineEvent::Agent {
            session,
            event: AgentEvent::ThoughtDelta("thinking".into()),
        };
        assert!(merge_engine_event(&mut current, other).is_some());
    }

    #[test]
    fn adjacent_tool_updates_coalesce() {
        use hl_core::{ToolCallId, ToolStatus, ToolUpdate};

        let session = SessionId::random();
        let id = ToolCallId::new("tool");
        let mut current = EngineEvent::Agent {
            session,
            event: AgentEvent::ToolUpdate(ToolUpdate {
                id: id.clone(),
                status: Some(ToolStatus::InProgress),
                title: None,
                content: Some(Vec::new()),
            }),
        };
        let next = EngineEvent::Agent {
            session,
            event: AgentEvent::ToolUpdate(ToolUpdate {
                id,
                status: None,
                title: Some("finished".into()),
                content: None,
            }),
        };
        assert!(merge_engine_event(&mut current, next).is_none());
        let EngineEvent::Agent {
            event: AgentEvent::ToolUpdate(update),
            ..
        } = &current
        else {
            panic!("tool update remains");
        };
        assert_eq!(update.status, Some(ToolStatus::InProgress));
        assert_eq!(update.title.as_deref(), Some("finished"));
        assert_eq!(update.content, Some(Vec::new()));
    }

    fn git_ok(cwd: &Path, args: &[&str]) {
        let output = git_command(cwd).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        git_ok(&root, &["init", "-b", "main"]);
        git_ok(&root, &["config", "user.email", "test@example.com"]);
        git_ok(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("README.md"), "test\n").unwrap();
        git_ok(&root, &["add", "README.md"]);
        git_ok(&root, &["commit", "-m", "initial"]);
        (dir, root)
    }

    #[cfg(unix)]
    #[test]
    fn large_untracked_patches_are_truncated() {
        let (_dir, root) = repo();
        let long = "x".repeat(1000);
        let text = (0..300)
            .map(|_| long.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(root.join("big.txt"), text).unwrap();
        let patch = git_patch(
            &root,
            &review::Change {
                status: *b"??",
                path: PathBuf::from("big.txt"),
                previous: None,
            },
        )
        .unwrap();
        assert!(patch.contains("Patch truncated."), "{patch}");
    }

    #[test]
    fn git_project_files_streaming_stops_at_the_limit() {
        let (_dir, root) = repo();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        git_ok(&root, &["add", "a.txt", "b.txt"]);
        let files = git_project_files(&root, 2).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|path| root.join(path).is_file()));
        assert!(project_files(&root).unwrap().contains(&"a.txt".to_owned()));
    }

    #[test]
    fn git_project_files_skip_unstaged_deletions() {
        let (_dir, root) = repo();
        std::fs::write(root.join("gone.txt"), "gone").unwrap();
        git_ok(&root, &["add", "gone.txt"]);
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        assert!(
            !git_project_files(&root, 10)
                .unwrap()
                .contains(&"gone.txt".to_owned())
        );
    }

    #[test]
    fn fallback_project_file_scan_skips_generated_dependency_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("node_modules/package")).unwrap();
        std::fs::create_dir_all(root.join("target/debug")).unwrap();
        std::fs::create_dir_all(root.join("src/build")).unwrap();
        std::fs::write(root.join("node_modules/package/index.js"), "dependency").unwrap();
        std::fs::write(root.join("target/debug/app"), "build output").unwrap();
        std::fs::write(root.join("src/main.rs"), "source").unwrap();
        std::fs::write(root.join("src/build/util.rs"), "source").unwrap();
        let files = project_files(root).unwrap();
        assert!(files.contains(&"src/main.rs".to_owned()));
        assert!(files.contains(&"src/build/util.rs".to_owned()));
        assert!(!files.iter().any(|path| path.starts_with("node_modules")));
        assert!(!files.iter().any(|path| path.starts_with("target")));
    }

    #[test]
    fn prompt_files_keep_the_initial_draft() {
        let file = create_prompt_file("draft prompt").unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "draft prompt");
    }

    #[cfg(unix)]
    #[test]
    fn prompt_files_are_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let file = create_prompt_file("secret draft").unwrap();
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
    }

    #[test]
    fn interactive_shell_args_match_the_shell_platform_behavior() {
        assert_eq!(
            interactive_shell_args(Path::new("/bin/zsh")),
            if cfg!(windows) {
                &[][..]
            } else {
                &["-o", "nopromptsp"][..]
            }
        );
        assert_eq!(
            interactive_shell_args(Path::new("/bin/bash")),
            if cfg!(target_os = "macos") {
                &["-l"][..]
            } else {
                &[][..]
            }
        );
        assert!(interactive_shell_args(Path::new("/bin/sh")).is_empty());
    }

    fn test_shell_process() -> (
        shell::PaneId,
        HashMap<shell::PaneId, ShellProcess>,
        std::sync::mpsc::Receiver<Vec<u8>>,
    ) {
        let pane = shell::PaneId::from_number(1);
        let (input, receiver) = std::sync::mpsc::sync_channel(SHELL_INPUT_QUEUE_CHUNKS);
        let process = ShellProcess {
            input: Some(input),
            input_queued: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            killer: None,
            master: None,
            remote: None,
            flow: Arc::new(ShellFlow::new()),
            exited: false,
            drained: false,
        };
        (pane, HashMap::from([(pane, process)]), receiver)
    }

    #[test]
    fn shell_input_is_chunked_without_changing_bytes() {
        let (pane, mut shells, receiver) = test_shell_process();
        let (actions, _inbox) = mpsc::unbounded_channel();
        let input = vec![b'x'; 4 * SHELL_INPUT_CHUNK_BYTES + 17];
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        assert_eq!(
            shell_operation(
                &mut shells,
                &actions,
                &paths,
                shell::Operation::Write {
                    pane,
                    bytes: input.clone(),
                },
            ),
            None
        );
        let mut written = Vec::new();
        while let Ok(chunk) = receiver.try_recv() {
            written.extend(chunk);
        }
        assert_eq!(written, input);
    }

    #[test]
    fn oversized_shell_input_is_rejected_before_writing() {
        let (pane, mut shells, receiver) = test_shell_process();
        let (actions, _inbox) = mpsc::unbounded_channel();
        let input = vec![b'x'; SHELL_INPUT_QUEUE_CHUNKS * SHELL_INPUT_CHUNK_BYTES + 1];
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        };
        assert_eq!(
            shell_operation(
                &mut shells,
                &actions,
                &paths,
                shell::Operation::Write { pane, bytes: input }
            ),
            Some(format!("Shell {} input queue is full", pane.number()))
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn shell_flow_blocks_until_output_is_acknowledged() {
        let flow = Arc::new(ShellFlow::new());
        assert!(flow.take(SHELL_OUTPUT_CREDIT));
        let reading = Arc::clone(&flow);
        let (done, waiting) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            assert!(reading.take(1));
            done.send(()).unwrap();
        });
        std::thread::sleep(std::time::Duration::from_millis(25));
        assert!(waiting.try_recv().is_err());
        flow.finish(vec![0; IO_CHUNK_BYTES].into());
        waiting
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        reader.join().unwrap();
    }

    #[test]
    fn shell_flow_close_unblocks_a_waiting_reader() {
        let flow = Arc::new(ShellFlow::new());
        assert!(flow.take(SHELL_OUTPUT_CREDIT));
        let reading = Arc::clone(&flow);
        let reader = std::thread::spawn(move || assert!(!reading.take(1)));
        std::thread::sleep(std::time::Duration::from_millis(25));
        flow.close();
        reader.join().unwrap();
    }

    #[test]
    fn verify_scripts_are_discovered_from_project_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".hyperlattice.toml"),
            "[scripts.verify]\ncommand = \"cargo test --workspace\"\ntimeout_secs = 120\n",
        )
        .unwrap();
        let scripts = discover_scripts(Some(dir.path()));
        assert_eq!(
            scripts
                .iter()
                .find(|script| script.name == "verify")
                .map(|script| script.command.as_str()),
            Some("cargo test --workspace")
        );
        assert_eq!(
            scripts
                .iter()
                .find(|script| script.name == "verify")
                .and_then(|script| script.timeout_secs),
            Some(120)
        );
    }

    #[test]
    fn discovery_skips_oversized_project_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut package = br#"{"scripts":{"verify":"npm test"}}"#.to_vec();
        package.resize(MAX_DISCOVERY_FILE_BYTES as usize + 8, b' ');
        std::fs::write(dir.path().join("package.json"), package).unwrap();
        std::fs::write(
            dir.path().join("Makefile"),
            vec![b'x'; MAX_DISCOVERY_FILE_BYTES as usize + 8],
        )
        .unwrap();
        let scripts = discover_scripts(Some(dir.path()));
        assert!(scripts.is_empty());
    }

    #[test]
    fn finish_worktree_removes_only_clean_merged_worktrees() {
        let (_dir, root) = repo();
        let wt = root.join(".worktrees").join("feature");
        git_ok(
            &root,
            &["worktree", "add", "-b", "feature", wt.to_str().unwrap()],
        );
        let session = SessionId::random();
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_git_action(
            GitAction::FinishWorktree {
                session,
                cwd: wt.clone(),
                root: root.clone(),
                branch: "feature".into(),
            },
            &actions,
        );
        assert!(!wt.exists());
        let branches = git_command(&root)
            .args(["branch", "--list", "feature"])
            .output()
            .unwrap();
        assert!(branches.stdout.is_empty());
        let mut finished = false;
        while let Ok(action) = rx.try_recv() {
            finished |= matches!(action, Action::WorktreeFinished { session: id } if id == session);
        }
        assert!(finished);
    }

    #[test]
    fn finish_worktree_refuses_dirty_worktrees() {
        let (_dir, root) = repo();
        let wt = root.join(".worktrees").join("dirty");
        git_ok(
            &root,
            &["worktree", "add", "-b", "dirty", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join("new.txt"), "dirty").unwrap();
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_git_action(
            GitAction::FinishWorktree {
                session: SessionId::random(),
                cwd: wt.clone(),
                root: root.clone(),
                branch: "dirty".into(),
            },
            &actions,
        );
        assert!(wt.exists());
        let mut finished = false;
        while let Ok(action) = rx.try_recv() {
            finished |= matches!(action, Action::WorktreeFinished { .. });
        }
        assert!(!finished);
    }

    #[test]
    fn finish_worktree_refuses_detached_heads() {
        let (_dir, root) = repo();
        let wt = root.join(".worktrees").join("detached");
        git_ok(
            &root,
            &["worktree", "add", "-b", "detached", wt.to_str().unwrap()],
        );
        git_ok(&wt, &["switch", "--detach"]);
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_git_action(
            GitAction::FinishWorktree {
                session: SessionId::random(),
                cwd: wt.clone(),
                root: root.clone(),
                branch: "detached".into(),
            },
            &actions,
        );
        assert!(wt.exists());
        let mut finished = false;
        while let Ok(action) = rx.try_recv() {
            finished |= matches!(action, Action::WorktreeFinished { .. });
        }
        assert!(!finished);
    }

    #[test]
    fn finish_worktree_refuses_unmerged_branches() {
        let (_dir, root) = repo();
        let wt = root.join(".worktrees").join("unmerged");
        git_ok(
            &root,
            &["worktree", "add", "-b", "unmerged", wt.to_str().unwrap()],
        );
        std::fs::write(wt.join("change.txt"), "unmerged").unwrap();
        git_ok(&wt, &["add", "change.txt"]);
        git_ok(&wt, &["commit", "-m", "unmerged"]);
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_git_action(
            GitAction::FinishWorktree {
                session: SessionId::random(),
                cwd: wt.clone(),
                root: root.clone(),
                branch: "unmerged".into(),
            },
            &actions,
        );
        assert!(wt.exists());
        let branches = git_command(&root)
            .args(["branch", "--list", "unmerged"])
            .output()
            .unwrap();
        assert!(!branches.stdout.is_empty());
        let mut finished = false;
        while let Ok(action) = rx.try_recv() {
            finished |= matches!(action, Action::WorktreeFinished { .. });
        }
        assert!(!finished);
    }

    #[cfg(unix)]
    #[test]
    fn pull_request_actions_call_gh_noninteractively() {
        let dir = tempfile::tempdir().unwrap();
        let gh = dir.path().join("gh");
        let args_file = dir.path().join("args");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\n[ \"$GH_PROMPT_DISABLED\" = 1 ] || exit 9\nprintf '%s\\n' \"$@\" > {}\nif [ \"$2\" = merge ]; then echo 'Pull request #42 will be added to the merge queue'; fi\n",
                args_file.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_pull_request_action(
            &gh,
            dir.path(),
            &["review", "--approve"],
            "Pull request approved.",
            &actions,
        );
        assert_eq!(
            std::fs::read_to_string(&args_file).unwrap(),
            "pr\nreview\n--approve\n"
        );
        let action = rx.try_recv().unwrap();
        assert!(matches!(
            action,
            Action::Notify(Notice {
                level: NoticeLevel::Success,
                ..
            })
        ));

        std::fs::remove_file(&args_file).unwrap();
        let method = "--squash".to_owned();
        run_pull_request_action(
            &gh,
            dir.path(),
            &["merge", "https://github.com/acme/widgets/pull/42", &method],
            "Pull request merge command completed.",
            &actions,
        );
        assert_eq!(
            std::fs::read_to_string(&args_file).unwrap(),
            "pr\nmerge\nhttps://github.com/acme/widgets/pull/42\n--squash\n"
        );
        let action = rx.try_recv().unwrap();
        assert!(matches!(
            action,
            Action::Notify(Notice {
                level: NoticeLevel::Success,
                text,
            }) if text == "Pull request #42 will be added to the merge queue"
        ));

        std::fs::remove_file(&args_file).unwrap();
        run_pull_request_action(
            &gh,
            dir.path(),
            &["merge", &method, "--auto"],
            "Pull request merge request completed.",
            &actions,
        );
        assert_eq!(
            std::fs::read_to_string(&args_file).unwrap(),
            "pr\nmerge\n--squash\n--auto\n"
        );

        std::fs::remove_file(&args_file).unwrap();
        run_pull_request_action(
            &gh,
            dir.path(),
            &["merge", "--disable-auto"],
            "Pull request auto-merge disabled.",
            &actions,
        );
        assert_eq!(
            std::fs::read_to_string(&args_file).unwrap(),
            "pr\nmerge\n--disable-auto\n"
        );
    }

    #[test]
    fn pull_request_actions_report_a_missing_working_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let (actions, mut rx) = tokio::sync::mpsc::unbounded_channel();
        run_pull_request_action(
            Path::new("gh"),
            &missing,
            &["review", "--approve"],
            "Pull request approved.",
            &actions,
        );
        let action = rx.try_recv().unwrap();
        assert!(matches!(
            action,
            Action::Notify(Notice {
                level: NoticeLevel::Warning,
                text,
            }) if text.contains("Working directory does not exist")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn keybinding_writes_follow_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.toml");
        let link = dir.path().join("keybindings.toml");
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        save_keybinding(&link, "ctrl+x", "app.quit", None, None).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let saved = std::fs::read_to_string(&target).unwrap();
        assert!(saved.contains("key = \"ctrl+x\""));
        assert!(saved.contains("command = \"app.quit\""));
    }

    #[cfg(unix)]
    #[test]
    fn keybinding_writes_fall_back_when_the_directory_is_read_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("keybindings.toml");
        std::fs::write(&target, "").unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let result = save_keybinding(&target, "ctrl+x", "app.quit", None, None);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert!(std::fs::read_to_string(&target).unwrap().contains("ctrl+x"));
    }
}

#[cfg(test)]
mod attention_alert_tests {
    #[test]
    fn standard_attention_alerts_use_bell_and_osc9() {
        let bytes = super::attention_alert_bytes_for(false);
        assert!(bytes.starts_with(b"\x07"));
        assert!(bytes.windows(4).any(|window| window == b"\x1b]9;"));
        assert!(!bytes.windows(5).any(|window| window == b"\x1b]777"));
    }

    #[test]
    fn konsole_attention_alerts_use_bell_and_osc777() {
        let bytes = super::attention_alert_bytes_for(true);
        assert!(bytes.starts_with(b"\x07"));
        assert!(bytes.windows(5).any(|window| window == b"\x1b]777"));
        assert!(!bytes.windows(4).any(|window| window == b"\x1b]9;"));
    }
}

#[cfg(test)]
mod prompt_stash_blob_tests {
    use super::*;
    use crate::prefs::PromptStashEntry;
    use crate::prefs::StashedImage;

    #[test]
    fn prompt_stash_blobs_are_written_content_addressed_and_reused() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = vec![1, 2, 3];
        let relative = PathBuf::from("prompt-stash-images")
            .join(format!("{}.png", composer::hex_digest(&bytes)));
        let mut blobs = HashMap::new();
        blobs.insert(relative.clone(), bytes.into());
        let persisted = write_prompt_stash_blobs(&blobs, directory.path()).unwrap();
        assert_eq!(persisted, vec![relative.clone()]);
        assert_eq!(
            std::fs::read(directory.path().join(&relative)).unwrap(),
            [1, 2, 3]
        );
        assert_eq!(
            write_prompt_stash_blobs(&blobs, directory.path()).unwrap(),
            vec![relative]
        );
    }

    #[test]
    fn handoff_transfer_sizes_are_human_readable() {
        assert_eq!(format_transfer_size(512), "512 B");
        assert_eq!(format_transfer_size(1536), "1.5 KiB");
        assert_eq!(format_transfer_size(3 * 1024 * 1024), "3.0 MiB");
    }

    #[test]
    fn prompt_stash_blob_paths_reject_traversal() {
        let directory = tempfile::tempdir().unwrap();
        let mut blobs = HashMap::new();
        for path in [
            "../escape.png",
            "other.txt",
            "prompt-stash-images/nested/blob.png",
        ] {
            blobs.clear();
            blobs.insert(PathBuf::from(path), vec![1].into());
            assert!(write_prompt_stash_blobs(&blobs, directory.path()).is_err());
        }
    }

    #[test]
    fn corrupt_prompt_stash_blobs_are_rewritten_and_not_read() {
        let directory = tempfile::tempdir().unwrap();
        let bytes = vec![1, 2, 3];
        let relative = PathBuf::from("prompt-stash-images")
            .join(format!("{}.png", composer::hex_digest(&bytes)));
        let mut blobs = HashMap::new();
        blobs.insert(relative.clone(), bytes.clone().into());
        write_prompt_stash_blobs(&blobs, directory.path()).unwrap();

        std::fs::write(directory.path().join(&relative), [0, 0, 0]).unwrap();
        write_prompt_stash_blobs(&blobs, directory.path()).unwrap();
        assert_eq!(
            std::fs::read(directory.path().join(&relative)).unwrap(),
            bytes
        );

        let image = StashedImage {
            mime: "image/png".into(),
            file: relative,
            size_bytes: bytes.len() as u64,
        };
        assert_eq!(
            read_prompt_stash_image(directory.path(), &image),
            Some(bytes)
        );
        std::fs::write(directory.path().join(&image.file), [0, 0, 0]).unwrap();
        assert_eq!(read_prompt_stash_image(directory.path(), &image), None);
    }

    #[test]
    fn prompt_stash_reads_reject_paths_outside_the_blob_directory() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(directory.path().join("other.bin"), [1]).unwrap();
        let image = StashedImage {
            mime: "image/png".into(),
            file: PathBuf::from("other.bin"),
            size_bytes: 1,
        };
        assert_eq!(read_prompt_stash_image(directory.path(), &image), None);
    }

    #[test]
    fn pruning_removes_only_unreferenced_prompt_stash_images() {
        let directory = tempfile::tempdir().unwrap();
        let image_dir = directory.path().join("prompt-stash-images");
        std::fs::create_dir_all(&image_dir).unwrap();
        std::fs::write(image_dir.join("keep.png"), [1]).unwrap();
        std::fs::write(image_dir.join("orphan.png"), [2]).unwrap();
        let mut prefs = Prefs::default();
        prefs.prompt_stash.push(PromptStashEntry {
            text: "image".into(),
            images: vec![StashedImage {
                mime: "image/png".into(),
                file: PathBuf::from("prompt-stash-images/keep.png"),
                size_bytes: 1,
            }],
            ..PromptStashEntry::default()
        });
        prune_prompt_stash_images(&prefs, directory.path()).unwrap();
        assert!(image_dir.join("keep.png").exists());
        assert!(!image_dir.join("orphan.png").exists());
    }
}

use crate::app::{self, Action, ActionSender, AppOptions, AppState, Effect};
use crate::clipboard;
use crate::keymap::Keymap;
use crate::paths::Paths;
use crate::prefs::Prefs;
use crate::theme::Theme;
use chrono::Utc;
use color_eyre::Result;
use futures::StreamExt;
use hl_core::{EngineCommand, EngineEvent, Notice, NoticeLevel};
use hl_engine::EngineHandle;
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
use std::io::{self, Stdout, stdout};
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
    let (actions, mut inbox) = mpsc::unbounded_channel::<Action>();

    let mut terminal = enter_terminal()?;
    let size = terminal.size()?;
    let mut state = AppState::new(AppOptions {
        theme,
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
    );
    let result = result.await;
    restore_terminal();
    result
}

async fn event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    state: &mut AppState,
    inbox: &mut mpsc::UnboundedReceiver<Action>,
    actions: &ActionSender,
    engine: &mpsc::UnboundedSender<EngineCommand>,
    paths: &Paths,
) -> Result<()> {
    loop {
        let size = terminal.size()?;
        if (size.width, size.height) != state.size {
            app::update(state, Action::Resize(size.width, size.height));
        }
        terminal.draw(|frame| app::view(state, frame))?;

        let Some(action) = inbox.recv().await else {
            return Ok(());
        };
        let mut effects = app::update(state, action);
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
                    let _ = actions.send(Action::ThemeLoaded { name, theme });
                    warnings
                        .into_iter()
                        .reduce(|all, next| format!("{all} {next}"))
                }
                Effect::SavePrefs => state
                    .prefs()
                    .save(&paths.prefs())
                    .err()
                    .map(|error| format!("Could not save preferences: {error}")),
                Effect::OpenInEditor(path) => Some(format!(
                    "Opening {} in an editor is not built yet.",
                    path.display()
                )),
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

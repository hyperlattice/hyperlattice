mod fixture;
pub(crate) mod transcripts;
use crate::app::{Action, AppOptions, AppState, Effect, update, view};
use crate::keymap::{KeyCombo, Keymap};
use crate::prefs::Prefs;
use crate::theme::Theme;
use chrono::{DateTime, TimeZone, Utc};
pub(crate) use fixture::fixture;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 29, 12, 0, 0).unwrap()
}

pub fn empty(width: u16, height: u16) -> AppState {
    with_prefs(width, height, test_prefs())
}

fn test_prefs() -> Prefs {
    Prefs {
        save_prompt_history: false,
        ..Prefs::default()
    }
}

pub fn with_prefs(width: u16, height: u16, prefs: Prefs) -> AppState {
    let (actions, _) = tokio::sync::mpsc::unbounded_channel();
    AppState::new(AppOptions {
        theme: Theme::dark(),
        themes: vec!["dark".into(), "light".into()],
        keymap: Keymap::defaults(),
        prefs,
        size: (width, height),
        now: now(),
        actions,
        requested_session: None,
        open_command: crate::app::OpenCommandContext::default(),
    })
}

pub fn snooze_sessions(
    state: &mut AppState,
    sessions: impl IntoIterator<Item = hl_core::SessionId>,
) {
    for session in sessions {
        crate::sidebar::snooze(&mut state.sidebar, &state.model, session, None);
    }
}

pub fn booted(width: u16, height: u16) -> AppState {
    booted_with_prefs(width, height, test_prefs())
}

pub fn booted_with_prefs(width: u16, height: u16, prefs: Prefs) -> AppState {
    let mut state = with_prefs(width, height, prefs);
    for event in fixture(now()).startup_events() {
        update(&mut state, Action::Engine(event));
    }
    if let Some(session) = state.model.active
        && state.model.forward_syncing(session)
    {
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::History {
                session,
                events: Vec::new(),
                complete: true,
                base_seq: 0,
                next_seq: 0,
                cursor_hash: 0,
                reset: true,
                speculative_tail: false,
                has_more: false,
            }),
        );
    }
    state
}

#[cfg(test)]
pub(crate) fn select_session(state: &mut AppState, title: &str) {
    let session = state
        .model
        .sessions()
        .find(|s| s.title == title)
        .expect("test session")
        .id;
    update(state, Action::SelectSession(session));
}

pub fn press(state: &mut AppState, key: &str) -> Vec<Effect> {
    let combo = KeyCombo::parse(key).expect("the key parses");
    update(
        state,
        Action::Key(KeyEvent::new(combo.code, combo.modifiers)),
    )
}

pub fn type_text(state: &mut AppState, text: &str) -> Vec<Effect> {
    text.chars()
        .flat_map(|c| {
            update(
                state,
                Action::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)),
            )
        })
        .collect()
}

pub fn render(state: &AppState) -> String {
    let (width, height) = state.size;
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a test terminal");
    terminal
        .draw(|frame| view(state, frame))
        .expect("the frame draws");
    let buffer = terminal.backend().buffer();
    let mut screen = String::new();
    for y in 0..height {
        let row: String = (0..width).map(|x| buffer[(x, y)].symbol()).collect();
        screen.push_str(row.trim_end());
        screen.push('\n');
    }
    screen
}

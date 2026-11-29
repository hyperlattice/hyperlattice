use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::prefs::Prefs;
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseEvent};
use ratatui::layout::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Accounts,
    Providers,
    Theme,
    Keybindings,
    Defaults,
    Usage,
}

impl Page {
    pub fn title(self) -> &'static str {
        match self {
            Page::Accounts => "Accounts",
            Page::Providers => "Providers",
            Page::Theme => "Theme",
            Page::Keybindings => "Keybindings",
            Page::Defaults => "Defaults",
            Page::Usage => "Usage",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: Option<Page>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Open(Page),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Picked { tag: String, value: String },
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("settings.open", "Settings: open"),
        CommandSpec::new("settings.close", "Settings: close"),
    ]
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

pub fn apply_prefs(_state: &mut State, _prefs: &Prefs) {}

pub fn write_prefs(_state: &State, _prefs: &mut Prefs) {}

pub fn update(state: &mut State, msg: Msg, _cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "settings.open" => state.open = Some(Page::Accounts),
            "settings.close" => state.open = None,
            _ => {}
        },
        Msg::Open(page) => state.open = Some(page),
        Msg::Key(key) if key.code == KeyCode::Esc => state.open = None,
        Msg::Key(_) | Msg::Mouse(_) | Msg::Paste(_) | Msg::Picked { .. } => {}
    }
    Vec::new()
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(page) = state.open else {
        return;
    };
    let Some(inner) = ui::panel(area, buf, page.title(), cx.theme) else {
        return;
    };
    buf.set_stringn(
        inner.x,
        inner.y,
        "Press Esc to close",
        inner.width as usize,
        cx.theme.fg(Role::TextMuted),
    );
}

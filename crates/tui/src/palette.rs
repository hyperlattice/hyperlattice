use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::layout::Rect;

#[derive(Clone, Debug, Default)]
pub struct State {
    open: bool,
    query: String,
    selected: usize,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new("palette.open", "Command palette")]
}

pub fn captures_input(state: &State) -> bool {
    state.open
}

fn matches<'a>(state: &State, specs: &'a [CommandSpec]) -> Vec<&'a CommandSpec> {
    let query = state.query.to_lowercase();
    specs
        .iter()
        .filter(|spec| spec.id != "palette.open")
        .filter(|spec| {
            spec.title.to_lowercase().contains(&query) || spec.id.to_lowercase().contains(&query)
        })
        .collect()
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) if command.id == "palette.open" => {
            *state = State {
                open: true,
                ..State::default()
            };
        }
        Msg::Command(_) | Msg::Mouse(_) => {}
        Msg::Paste(text) => {
            state.query.extend(text.chars().filter(|c| !c.is_control()));
            state.selected = 0;
        }
        Msg::Key(key) => match key.code {
            KeyCode::Esc => state.open = false,
            KeyCode::Down => {
                let last = matches(state, cx.commands.specs()).len().saturating_sub(1);
                state.selected = (state.selected + 1).min(last);
            }
            KeyCode::Up => state.selected = state.selected.saturating_sub(1),
            KeyCode::Enter => {
                let chosen = matches(state, cx.commands.specs())
                    .get(state.selected)
                    .map(|spec| Action::Command(Command::new(spec.id.clone())));
                state.open = false;
                return chosen.into_iter().collect();
            }
            KeyCode::Backspace => {
                state.query.pop();
                state.selected = 0;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                state.query.push(c);
                state.selected = 0;
            }
            _ => {}
        },
    }
    Vec::new()
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if !state.open {
        return;
    }
    let found = matches(state, cx.commands.specs());
    let height = u16::try_from(found.len()).unwrap_or(u16::MAX).min(12) + 3;
    let Some(inner) = ui::panel(ui::centered(area, 70, height), buf, "Commands", cx.theme) else {
        return;
    };
    buf.set_stringn(
        inner.x,
        inner.y,
        format!("> {}_", state.query),
        inner.width as usize,
        cx.theme.fg(Role::Text),
    );
    for (index, (row, spec)) in (inner.y + 1..inner.bottom()).zip(found).enumerate() {
        let style = if index == state.selected {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(inner.x, row, inner.width, 1), style);
        buf.set_stringn(
            inner.x,
            row,
            format!(" {}", spec.title),
            inner.width as usize,
            style,
        );
        if let Some(key) = cx.keymap.key_for(&spec.id) {
            let hint = format!("{key} ");
            let x = inner.right().saturating_sub(hint.len() as u16);
            buf.set_string(x, row, hint, style.fg(cx.theme.color(Role::TextMuted)));
        }
    }
}

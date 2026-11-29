use crate::app::{Action, ActionSender, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::theme::Role;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders, Widget};

#[derive(Debug)]
pub struct State {
    open: bool,
    height: u16,
    #[allow(dead_code)]
    actions: ActionSender,
}

impl State {
    pub fn new(actions: ActionSender) -> Self {
        Self {
            open: false,
            height: 12,
            actions,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Layout(Option<Rect>),
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("terminal.toggle", "Terminal: open or close the drawer"),
        CommandSpec::new("terminal.new", "Terminal: new terminal"),
        CommandSpec::new("terminal.split", "Terminal: split"),
        CommandSpec::new("terminal.close", "Terminal: close the focused terminal"),
    ]
}

pub fn is_open(state: &State) -> bool {
    state.open
}

pub fn preferred_height(state: &State) -> u16 {
    state.height
}

pub fn update(state: &mut State, msg: Msg, _cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) if command.id == "terminal.toggle" => {
            state.open = !state.open;
            vec![Action::Focus(if state.open {
                Focus::Terminal
            } else {
                Focus::Composer
            })]
        }
        Msg::Command(_) | Msg::Key(_) | Msg::Mouse(_) | Msg::Paste(_) | Msg::Layout(_) => {
            Vec::new()
        }
    }
}

pub fn view(_state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Terminal;
    let block = Block::new()
        .borders(Borders::TOP)
        .title(" Terminal ")
        .border_style(cx.theme.fg(if focused {
            Role::BorderFocus
        } else {
            Role::Border
        }))
        .style(cx.theme.pair(Role::TextMuted, Role::TerminalBg));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.is_empty() {
        return;
    }
    buf.set_stringn(
        inner.x,
        inner.y,
        "The terminal drawer is not built yet.",
        inner.width as usize,
        cx.theme.fg(Role::TextMuted),
    );
}

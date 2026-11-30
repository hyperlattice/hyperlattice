use crate::app::{Action, ActionSender, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::layout::{
    Direction, SplitAxis, Splits, terminal_neighbor, terminal_regions, terminal_tabs,
};
use crate::{theme::Role, ui};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::widgets::{Block, Borders, Widget};
use std::path::PathBuf;
use tui_term::widget::{Cursor, PseudoTerminal};

const MAX_SPLITS: usize = 6;
const SCROLLBACK: usize = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PaneId(u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Spawn {
        pane: PaneId,
        cwd: Option<PathBuf>,
        rows: u16,
        cols: u16,
    },
    Resize {
        pane: PaneId,
        rows: u16,
        cols: u16,
    },
    Write {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    Close(PaneId),
}

pub struct State {
    open: bool,
    tabs: Vec<Tab>,
    tab: usize,
    next_id: u64,
}

struct Tab {
    panes: Vec<Pane>,
    active: usize,
    splits: Splits<PaneId>,
    zoomed: bool,
}

struct Pane {
    id: PaneId,
    cwd: Option<PathBuf>,
    parser: Option<vt100::Parser<Replies>>,
    ended: bool,
    pending_input: Option<String>,
}

#[derive(Default)]
struct Replies(Vec<u8>);

impl vt100::Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        final_char: char,
    ) {
        if first.is_none() && second.is_none() && final_char == 'n' {
            match params {
                [[5]] => self.0.extend_from_slice(b"\x1b[0n"),
                [[6]] => {
                    let (row, column) = screen.cursor_position();
                    self.0
                        .extend_from_slice(format!("\x1b[{};{}R", row + 1, column + 1).as_bytes());
                }
                _ => {}
            }
        }
    }
}

impl State {
    pub fn new(_actions: ActionSender) -> Self {
        Self {
            open: false,
            tabs: Vec::new(),
            tab: 0,
            next_id: 1,
        }
    }

    fn pane(&mut self, cx: &UpdateCx) -> Pane {
        let id = PaneId(self.next_id);
        self.next_id += 1;
        Pane {
            id,
            cwd: cx.model.active_session().map(|session| session.cwd.clone()),
            parser: None,
            ended: false,
            pending_input: None,
        }
    }

    fn add_tab(&mut self, cx: &UpdateCx) {
        let pane = self.pane(cx);
        self.tab = self.tabs.len();
        self.tabs.push(Tab {
            splits: Splits::Pane(pane.id),
            panes: vec![pane],
            active: 0,
            zoomed: false,
        });
    }

    fn active(&mut self) -> Option<&mut Pane> {
        let tab = self.tabs.get_mut(self.tab)?;
        tab.panes.get_mut(tab.active)
    }

    fn by_id(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.tabs
            .iter_mut()
            .flat_map(|tab| &mut tab.panes)
            .find(|pane| pane.id == id)
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Layout(Option<Rect>),
    Run {
        cwd: Option<PathBuf>,
        command: String,
    },
    Output {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    Exited(PaneId),
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("terminal.toggle", "Terminal: open or close the drawer"),
        ("terminal.new", "Terminal: new terminal tab"),
        ("terminal.split", "Terminal: split the selected tab"),
        ("terminal.splitDown", "Terminal: split below"),
        ("terminal.zoom", "Terminal: toggle split zoom"),
        (
            "terminal.focusLeft",
            "Terminal: focus the split to the left",
        ),
        (
            "terminal.focusRight",
            "Terminal: focus the split to the right",
        ),
        ("terminal.focusUp", "Terminal: focus the split above"),
        ("terminal.focusDown", "Terminal: focus the split below"),
        ("terminal.selectTab", "Terminal: select a tab by number"),
        ("terminal.selectPane", "Terminal: select a pane by number"),
        ("terminal.close", "Terminal: close the focused terminal"),
        ("terminal.nextTab", "Terminal: next terminal tab"),
        ("terminal.prevTab", "Terminal: previous terminal tab"),
        ("terminal.nextPane", "Terminal: focus the next split"),
    ]
    .into_iter()
    .map(|(id, title)| {
        let spec = CommandSpec::new(id, title);
        if matches!(id, "terminal.selectTab" | "terminal.selectPane") {
            spec.hidden()
        } else {
            spec
        }
    })
    .collect()
}

pub fn is_open(state: &State) -> bool {
    state.open
}

pub fn preferred_height(_state: &State) -> u16 {
    12
}

fn effect(op: Operation) -> Action {
    Action::Effect(Effect::Terminal(op))
}

fn sync_layout(state: &mut State, area: Option<Rect>) -> Vec<Action> {
    let (Some(tab), Some(area)) = (state.tabs.get_mut(state.tab), area) else {
        return Vec::new();
    };
    let regions = terminal_regions(area, &tab.splits, tab.panes[tab.active].id, tab.zoomed);
    let mut actions = Vec::new();
    for (id, place) in regions.panes {
        let Some(pane) = tab.panes.iter_mut().find(|pane| pane.id == id) else {
            continue;
        };
        if place.is_empty() || pane.ended {
            continue;
        }
        let (rows, cols) = (place.height, place.width);
        if let Some(parser) = &mut pane.parser {
            if parser.screen().size() != (rows, cols) {
                parser.screen_mut().set_size(rows, cols);
                actions.push(effect(Operation::Resize {
                    pane: pane.id,
                    rows,
                    cols,
                }));
            }
        } else {
            pane.parser = Some(vt100::Parser::new_with_callbacks(
                rows,
                cols,
                SCROLLBACK,
                Replies::default(),
            ));
            actions.push(effect(Operation::Spawn {
                pane: pane.id,
                cwd: pane.cwd.clone(),
                rows,
                cols,
            }));
            if let Some(cmd) = pane.pending_input.take() {
                actions.push(effect(Operation::Write {
                    pane: pane.id,
                    bytes: format!("{cmd}\r").into_bytes(),
                }));
            }
        }
    }
    actions
}

fn command(state: &mut State, command: &Command, cx: &UpdateCx) -> Vec<Action> {
    let mut actions = Vec::new();
    match command.id.as_str() {
        "terminal.toggle" => {
            state.open = !state.open;
            if state.open && state.tabs.is_empty() {
                state.add_tab(cx);
            }
        }
        "terminal.new" => {
            state.open = true;
            state.add_tab(cx);
        }
        "terminal.split" | "terminal.splitDown" => {
            let axis = if command.id == "terminal.split" {
                SplitAxis::Columns
            } else {
                SplitAxis::Rows
            };
            if let Some(tab) = state.tabs.get(state.tab)
                && tab.panes.len() < MAX_SPLITS
                && let Some(area) = cx.layout.terminal
                && let Some((_, pane_area)) =
                    terminal_regions(area, &tab.splits, tab.panes[tab.active].id, false)
                        .panes
                        .into_iter()
                        .find(|(id, _)| *id == tab.panes[tab.active].id)
                && match axis {
                    SplitAxis::Columns => pane_area.width >= 17,
                    SplitAxis::Rows => pane_area.height >= 5,
                }
            {
                let cwd = tab.panes[tab.active].cwd.clone();
                let mut pane = state.pane(cx);
                pane.cwd = cwd;
                let tab = &mut state.tabs[state.tab];
                tab.splits.split(tab.panes[tab.active].id, pane.id, axis);
                tab.active += 1;
                tab.panes.insert(tab.active, pane);
                tab.zoomed = false;
            }
        }
        "terminal.zoom" => {
            if let Some(tab) = state.tabs.get_mut(state.tab)
                && tab.panes.len() > 1
            {
                tab.zoomed = !tab.zoomed;
            }
        }
        "terminal.focusLeft"
        | "terminal.focusRight"
        | "terminal.focusUp"
        | "terminal.focusDown" => {
            let direction = match command.id.as_str() {
                "terminal.focusLeft" => Direction::Left,
                "terminal.focusRight" => Direction::Right,
                "terminal.focusUp" => Direction::Up,
                _ => Direction::Down,
            };
            if let Some(tab) = state.tabs.get_mut(state.tab)
                && let Some(area) = cx.layout.terminal
            {
                let active = tab.panes[tab.active].id;
                let regions = terminal_regions(area, &tab.splits, active, false);
                if let Some(id) = terminal_neighbor(&regions.panes, active, direction)
                    && let Some(index) = tab.panes.iter().position(|pane| pane.id == id)
                {
                    tab.active = index;
                }
            }
        }
        "terminal.close" => {
            if let Some(tab) = state.tabs.get_mut(state.tab) {
                let pane = tab.panes.remove(tab.active);
                actions.push(effect(Operation::Close(pane.id)));
                if tab.panes.is_empty() {
                    state.tabs.remove(state.tab);
                    state.tab = state.tab.min(state.tabs.len().saturating_sub(1));
                    state.open = !state.tabs.is_empty();
                } else {
                    if let Some(splits) = tab.splits.clone().without(pane.id) {
                        tab.splits = splits;
                    }
                    tab.active = tab.active.min(tab.panes.len() - 1);
                    tab.zoomed &= tab.panes.len() > 1;
                }
            }
        }
        "terminal.selectTab" => {
            if let Some(index) = command
                .arg
                .as_deref()
                .and_then(|arg| arg.parse::<usize>().ok())
                .and_then(|index| index.checked_sub(1))
                && index < state.tabs.len()
            {
                state.tab = index;
            }
        }
        "terminal.selectPane" => {
            if let Some(id) = command
                .arg
                .as_deref()
                .and_then(|arg| arg.parse::<u64>().ok())
                && let Some(tab) = state.tabs.get_mut(state.tab)
                && let Some(index) = tab.panes.iter().position(|pane| pane.id == PaneId(id))
            {
                tab.active = index;
            }
        }
        "terminal.nextTab" | "terminal.prevTab" => {
            let count = state.tabs.len();
            if count > 0 {
                let step = if command.id == "terminal.nextTab" {
                    1
                } else {
                    count - 1
                };
                state.tab = (state.tab + step) % count;
            }
        }
        "terminal.nextPane" => {
            if let Some(tab) = state.tabs.get_mut(state.tab) {
                tab.active = (tab.active + 1) % tab.panes.len();
            }
        }
        _ => return actions,
    }
    actions.push(Action::Focus(if state.open {
        Focus::Terminal
    } else {
        Focus::Composer
    }));
    if state.open {
        actions.extend(sync_layout(state, cx.layout.terminal));
    }
    actions
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(cmd) => return command(state, &cmd, cx),
        Msg::Layout(area) => return sync_layout(state, area),
        Msg::Run { cwd, command } => {
            state.open = true;
            let mut pane = state.pane(cx);
            if let Some(dir) = cwd {
                pane.cwd = Some(dir);
            }
            pane.pending_input = Some(command);
            state.tab = state.tabs.len();
            state.tabs.push(Tab {
                splits: Splits::Pane(pane.id),
                panes: vec![pane],
                active: 0,
                zoomed: false,
            });
            let mut actions = sync_layout(state, cx.layout.terminal);
            actions.push(Action::Focus(Focus::Terminal));
            return actions;
        }
        Msg::Output { pane, bytes } => {
            if let Some(parser) = state.by_id(pane).and_then(|pane| pane.parser.as_mut()) {
                parser.process(&bytes);
                let bytes = std::mem::take(&mut parser.callbacks_mut().0);
                if !bytes.is_empty() {
                    return vec![effect(Operation::Write { pane, bytes })];
                }
            }
        }
        Msg::Exited(pane) => {
            if let Some(pane) = state.by_id(pane) {
                pane.ended = true;
            }
        }
        Msg::Key(key) => {
            if let Some(pane) = state.active()
                && !pane.ended
                && let Some(parser) = &mut pane.parser
                && let Some(bytes) = key_bytes(key, parser.screen().application_cursor())
            {
                parser.screen_mut().set_scrollback(0);
                return vec![effect(Operation::Write {
                    pane: pane.id,
                    bytes,
                })];
            }
        }
        Msg::Paste(text) => {
            if let Some(pane) = state.active()
                && !pane.ended
                && let Some(parser) = &mut pane.parser
            {
                let bytes = if parser.screen().bracketed_paste() {
                    format!("\x1b[200~{text}\x1b[201~").into_bytes()
                } else {
                    text.into_bytes()
                };
                parser.screen_mut().set_scrollback(0);
                return vec![effect(Operation::Write {
                    pane: pane.id,
                    bytes,
                })];
            }
        }
        Msg::Mouse(mouse) => {
            if let Some(area) = cx.layout.terminal
                && mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && let Some((index, _)) = terminal_tabs(area, state.tabs.len(), state.tab)
                    .find(|(_, rect)| ui::contains(*rect, mouse.column, mouse.row))
            {
                return vec![Action::Command(Command::with_arg(
                    "terminal.selectTab",
                    (index + 1).to_string(),
                ))];
            }
            if let Some(area) = cx.layout.terminal
                && let Some(tab) = state.tabs.get_mut(state.tab)
                && let Some((id, _)) =
                    terminal_regions(area, &tab.splits, tab.panes[tab.active].id, tab.zoomed)
                        .panes
                        .into_iter()
                        .find(|(_, rect)| ui::contains(*rect, mouse.column, mouse.row))
                && let Some(index) = tab.panes.iter().position(|pane| pane.id == id)
            {
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    return vec![Action::Command(Command::with_arg(
                        "terminal.selectPane",
                        id.0.to_string(),
                    ))];
                } else if let Some(parser) = tab.panes[index].parser.as_mut() {
                    let screen = parser.screen_mut();
                    let offset = screen.scrollback();
                    match mouse.kind {
                        MouseEventKind::ScrollUp => screen.set_scrollback(offset.saturating_add(3)),
                        MouseEventKind::ScrollDown => {
                            screen.set_scrollback(offset.saturating_sub(3))
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    Vec::new()
}

fn key_bytes(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let cursor = |c| format!("\x1b{}{c}", if application_cursor { 'O' } else { '[' });
    let text = match key.code {
        KeyCode::Enter => "\r".into(),
        KeyCode::Backspace => "\x7f".into(),
        KeyCode::Tab => "\t".into(),
        KeyCode::BackTab => "\x1b[Z".into(),
        KeyCode::Esc => "\x1b".into(),
        KeyCode::Up => cursor('A'),
        KeyCode::Down => cursor('B'),
        KeyCode::Right => cursor('C'),
        KeyCode::Left => cursor('D'),
        KeyCode::Home => cursor('H'),
        KeyCode::End => cursor('F'),
        KeyCode::Insert => "\x1b[2~".into(),
        KeyCode::Delete => "\x1b[3~".into(),
        KeyCode::PageUp => "\x1b[5~".into(),
        KeyCode::PageDown => "\x1b[6~".into(),
        KeyCode::F(n @ 1..=4) => format!("\x1bO{}", char::from(b'P' + n - 1)),
        KeyCode::F(n @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)];
            format!("\x1b[{code}~")
        }
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
            match c.to_ascii_uppercase() {
                c @ ('@'..='_') => char::from(c as u8 & 0x1f).to_string(),
                ' ' => "\0".into(),
                '?' => "\x7f".into(),
                _ => return None,
            }
        }
        KeyCode::Char(c) => c.to_string(),
        _ => return None,
    };
    let mut bytes = Vec::with_capacity(text.len() + 1);
    if key.modifiers.contains(KeyModifiers::ALT) {
        bytes.push(0x1b);
    }
    bytes.extend_from_slice(text.as_bytes());
    Some(bytes)
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Terminal;
    let Some(tab) = state.tabs.get(state.tab) else {
        return;
    };
    let theme = cx.theme;
    let style = theme.pair(Role::Text, Role::TerminalBg);
    let shell = &tab.panes[tab.active];
    let status = if shell.ended { " · Exited" } else { "" };
    let zoom = if tab.zoomed { " · Zoomed" } else { "" };
    let title = format!(
        " Terminal {}/{} · Shell {} · {} pane(s){status}{zoom} ",
        state.tab + 1,
        state.tabs.len(),
        shell.id.0,
        tab.panes.len()
    );
    Block::new()
        .borders(Borders::TOP)
        .title(title)
        .border_style(theme.fg(if focused {
            Role::BorderFocus
        } else {
            Role::Border
        }))
        .style(style)
        .render(area, buf);
    for (index, rect) in terminal_tabs(area, state.tabs.len(), state.tab) {
        let style = if index == state.tab {
            theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            style
        };
        buf.set_style(rect, style);
        buf.set_stringn(
            rect.x,
            rect.y,
            format!(" {} ", index + 1),
            usize::from(rect.width),
            style,
        );
    }
    let regions = terminal_regions(area, &tab.splits, shell.id, tab.zoomed);
    for (axis, divider) in regions.dividers {
        let symbol = match axis {
            SplitAxis::Columns => "│",
            SplitAxis::Rows => "─",
        };
        for y in divider.y..divider.bottom() {
            for x in divider.x..divider.right() {
                buf.set_stringn(x, y, symbol, 1, theme.fg(Role::Border));
            }
        }
    }
    for (id, rect) in regions.panes {
        if rect.is_empty() {
            continue;
        }
        if let Some(pane) = tab.panes.iter().find(|pane| pane.id == id)
            && let Some(parser) = &pane.parser
        {
            let mut cursor = Cursor::default();
            if !focused || id != shell.id || pane.ended || parser.screen().scrollback() > 0 {
                cursor.hide();
            }
            PseudoTerminal::new(parser.screen())
                .style(style)
                .cursor(cursor)
                .render(rect, buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Msg, Operation};
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render};

    #[test]
    fn a_shell_gets_cursor_position_reports_even_across_reads() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+t")[..]
        else {
            panic!("opening the drawer did not spawn a shell");
        };
        assert!(render(&state).contains("Terminal 1/1"));
        let output = |bytes: &[u8]| {
            Action::Terminal(Msg::Output {
                pane,
                bytes: bytes.to_vec(),
            })
        };
        assert!(update(&mut state, output(b"abc\x1b[6")).is_empty());
        assert_eq!(
            update(&mut state, output(b"n")),
            vec![Effect::Terminal(Operation::Write {
                pane,
                bytes: b"\x1b[1;4R".to_vec(),
            })]
        );
        assert!(render(&state).contains("abc"));
        assert_eq!(
            press(&mut state, "ctrl+w"),
            vec![Effect::Terminal(Operation::Close(pane))]
        );
        assert!(!render(&state).contains("Terminal 1/1"));
    }

    #[test]
    fn nested_splits_focus_and_zoom_the_shell_that_receives_input() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane: left, .. })] =
            press(&mut state, "ctrl+t")[..]
        else {
            panic!("expected the first shell");
        };
        let side_by_side = press(&mut state, "ctrl+d");
        let Some(Effect::Terminal(Operation::Spawn {
            pane: right,
            rows,
            cols,
            ..
        })) = side_by_side.last()
        else {
            panic!("expected the right shell");
        };
        let stacked = press(&mut state, "ctrl+shift+d");
        let Some(Effect::Terminal(Operation::Spawn {
            pane: bottom,
            rows: bottom_rows,
            cols: bottom_cols,
            ..
        })) = stacked.last()
        else {
            panic!("expected the bottom shell");
        };
        assert_ne!(right, bottom);
        assert_eq!(cols, bottom_cols);
        assert!(bottom_rows < rows);
        press(&mut state, "ctrl+alt+left");
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Terminal(Operation::Write {
                pane: left,
                bytes: b"x".to_vec()
            })]
        );
        assert!(
            matches!(press(&mut state, "ctrl+shift+z")[..], [Effect::Terminal(Operation::Resize { pane, cols: 100, .. })] if pane == left)
        );
        assert!(render(&state).contains("Zoomed"));
        press(&mut state, "ctrl+alt+right");
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Terminal(Operation::Write {
                pane: *right,
                bytes: b"x".to_vec()
            })]
        );
    }
}

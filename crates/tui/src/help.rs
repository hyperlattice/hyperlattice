use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::keymap::Keymap;
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Default)]
pub struct State {
    open: bool,
    offset: usize,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("help.open", "Help: show keyboard shortcuts"),
        CommandSpec::new("help.close", "Help: close the shortcuts").hidden(),
    ]
}

pub fn captures_input(state: &State) -> bool {
    state.open
}

enum Line {
    Section(&'static str),
    Key(String, &'static str),
}

const KEY_GAP: usize = 2;

fn lines(keymap: &Keymap) -> Vec<Line> {
    let key =
        |id: &str, fallback: &str| ui::key_label(keymap, id).unwrap_or_else(|| fallback.into());
    let bound = |id: &str, fallback: &str, what: &'static str| Line::Key(key(id, fallback), what);
    let both = |first: (&str, &str), second: (&str, &str), what: &'static str| {
        Line::Key(
            format!("{} / {}", key(first.0, first.1), key(second.0, second.1)),
            what,
        )
    };
    let literal = |key: &str, what: &'static str| Line::Key(key.into(), what);
    vec![
        Line::Section("Prompt"),
        literal("Enter", "Send, or steer the running turn"),
        literal("Tab", "Queue a follow-up while a turn runs"),
        bound(
            "composer.sendNext",
            "Ctrl+Enter",
            "Send and open the next chat",
        ),
        literal("Alt+Enter", "New line"),
        literal("Alt+Up", "Edit the last queued prompt"),
        bound(
            "composer.queueInspect",
            "Alt+Q",
            "Inspect and manage queued prompts",
        ),
        bound("composer.stash", "Ctrl+S", "Stash or restore the prompt"),
        bound(
            "composer.pasteInline",
            "Ctrl+Shift+V",
            "Paste large text inline",
        ),
        bound(
            "composer.steerQueued",
            "Ctrl+Enter",
            "Send the oldest queued prompt now",
        ),
        literal("/", "Slash commands"),
        literal("!", "Run a shell command"),
        bound("composer.searchHistory", "Ctrl+R", "Search prompt history"),
        bound(
            "composer.externalEditor",
            "Ctrl+G",
            "Edit the prompt in your editor",
        ),
        literal("Esc", "Close a menu or cancel the running turn"),
        Line::Section("Chats"),
        bound("session.new", "Ctrl+N", "New chat in this folder"),
        bound("palette.open", "Ctrl+P", "Find chats, folders and commands"),
        bound("sidebar.toggle", "Ctrl+B", "Show or hide the chats list"),
        both(
            ("session.next", "Ctrl+Tab"),
            ("session.prev", "Alt+Left"),
            "Next / previous chat",
        ),
        literal("Alt+1..9", "Jump to a chat by number"),
        bound("session.tree", "Ctrl+Shift+T", "Conversation tree"),
        literal("/handoff", "Move chat/workspace to a node"),
        Line::Section("Split screen"),
        literal(
            "/spawn [--node host]",
            "Add a shell pane (host/auto, --require)",
        ),
        bound("terminal.grid", "Ctrl+Shift+G", "Show a grid of chats"),
        bound("terminal.splitShell", "Ctrl+Alt+D", "Open a shell pane"),
        bound(
            "terminal.splitShellDown",
            "Ctrl+Alt+Shift+D",
            "Open a shell pane below",
        ),
        bound(
            "chat.toggle",
            "Ctrl+Shift+B",
            "Collapse or show the main chat",
        ),
        bound("terminal.close", "Ctrl+W", "Close the focused pane"),
        bound("terminal.toggle", "Ctrl+T", "Show or hide the side panel"),
        bound("focus.next", "F6", "Focus the next pane"),
        literal(
            "Ctrl+B v/-/h/j/k/l",
            "Split, focus (HJKL swaps), c/1..9 tabs",
        ),
        literal(
            "Ctrl+B g/m/t/r/[/w",
            "GoTo, Machines, Popup, Resize, Copy, Nav",
        ),
        literal(
            "Ctrl+B b/z/s · Mouse",
            "Rail/Zoom/Sync; menu, 2x/3x copy, URL",
        ),
        Line::Section("Model & modes"),
        bound("composer.model", "Alt+P", "Choose a model"),
        both(
            ("composer.effortUp", "Alt+."),
            ("composer.effortDown", "Alt+,"),
            "Raise / lower reasoning",
        ),
        bound(
            "composer.cycleMode",
            "Shift+Tab",
            "Switch build / plan mode",
        ),
        bound("composer.permission", "Alt+A", "Choose a permission mode"),
        bound("composer.fast", "Alt+F", "Toggle fast mode"),
        bound("accounts.switch", "Alt+S", "Switch account"),
        Line::Section("Transcript"),
        bound("transcript.search", "Ctrl+F", "Search the transcript"),
        both(
            ("transcript.prevPrompt", "Ctrl+Up"),
            ("transcript.nextPrompt", "Ctrl+Down"),
            "Previous / next prompt",
        ),
        bound("transcript.copyLast", "Ctrl+X", "Copy the last response"),
        bound(
            "transcript.toggleVerbose",
            "Alt+O",
            "Expand all tool output",
        ),
        bound(
            "transcript.toggleThinking",
            "Alt+T",
            "Show or hide thinking",
        ),
        bound("transcript.toggleRaw", "Alt+R", "Plain-text scrollback"),
        bound(
            "transcript.clearView",
            "Ctrl+L",
            "Clear the view, keep the history",
        ),
        Line::Section("Workspace"),
        bound("review.open", "Alt+G", "Review Git changes"),
        bound("git.branch", "Alt+B", "Switch or create a branch"),
        bound("inspector.context", "Alt+I", "Context and token use"),
        bound("settings.open", "Ctrl+,", "Settings"),
        literal("?", "This list"),
        bound("app.quit", "Ctrl+D", "Quit"),
    ]
}

fn key_width(lines: &[Line]) -> usize {
    lines
        .iter()
        .filter_map(|line| match line {
            Line::Key(key, _) => Some(key.width()),
            Line::Section(_) => None,
        })
        .max()
        .unwrap_or(0)
}

fn bounds(area: Rect, count: usize) -> Rect {
    ui::centered(area, 70, u16::try_from(count + 3).unwrap_or(u16::MAX))
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    let count = lines(cx.keymap).len();
    let visible = usize::from(bounds(cx.layout.area, count).height.saturating_sub(3));
    let limit = count.saturating_sub(visible);
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "help.open" => {
                state.open = true;
                state.offset = 0;
            }
            "help.close" => state.open = false,
            _ => {}
        },
        Msg::Key(key) => match key.code {
            KeyCode::Esc | KeyCode::Char('?' | 'q') | KeyCode::Enter => state.open = false,
            KeyCode::Up => state.offset = state.offset.saturating_sub(1),
            KeyCode::Down => state.offset = (state.offset + 1).min(limit),
            KeyCode::PageUp | KeyCode::Home => state.offset = 0,
            KeyCode::PageDown | KeyCode::End => state.offset = limit,
            _ => {}
        },
        Msg::Mouse(mouse) => match mouse.kind {
            MouseEventKind::ScrollUp => state.offset = state.offset.saturating_sub(2),
            MouseEventKind::ScrollDown => state.offset = (state.offset + 2).min(limit),
            MouseEventKind::Down(MouseButton::Left)
                if !ui::contains(bounds(cx.layout.area, count), mouse.column, mouse.row) =>
            {
                state.open = false;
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
    let lines = lines(cx.keymap);
    let Some(inner) = ui::panel(
        bounds(area, lines.len()),
        buf,
        "Keyboard shortcuts",
        cx.theme,
    ) else {
        return;
    };
    let width = usize::from(inner.width);
    let keys = key_width(&lines);
    let body = Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    );
    for (y, line) in (body.y..body.bottom()).zip(lines.iter().skip(state.offset)) {
        match line {
            Line::Section(title) => {
                buf.set_stringn(inner.x + 1, y, *title, width, cx.theme.fg(Role::Accent));
            }
            Line::Key(key, what) => {
                buf.set_stringn(
                    inner.x + 3,
                    y,
                    key,
                    width.saturating_sub(3),
                    cx.theme.fg(Role::Text),
                );
                let x = 3 + keys + KEY_GAP;
                if x < width {
                    buf.set_stringn(
                        inner.x + x as u16,
                        y,
                        *what,
                        width - x,
                        cx.theme.fg(Role::TextMuted),
                    );
                }
            }
        }
    }
    if inner.height > 1 {
        buf.set_stringn(
            inner.x + 1,
            inner.bottom() - 1,
            "Esc close  ·  Up and Down scroll",
            width,
            cx.theme.fg(Role::TextFaint),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{Line, lines};
    use crate::keymap::Keymap;
    use crate::testing::{booted, press, render, type_text};
    use std::collections::HashSet;

    #[test]
    fn each_shortcut_is_listed_once_and_shown_in_full() {
        let mut state = booted(100, 60);
        type_text(&mut state, "?");
        let screen = render(&state);
        let mut seen = HashSet::new();
        for line in lines(&Keymap::defaults()) {
            let Line::Key(key, what) = line else {
                continue;
            };
            assert!(seen.insert(what), "{what} is listed twice");
            assert!(
                screen
                    .lines()
                    .any(|row| row.contains(&format!(" {key} ")) && row.contains(what)),
                "{key} {what} is clipped\n{screen}"
            );
        }
        for key in ["Ctrl+U", "Alt+G", "/spawn", "Ctrl+D"] {
            assert!(screen.contains(key), "{key}");
        }
    }

    #[test]
    fn question_mark_on_an_empty_prompt_lists_the_shortcuts() {
        let mut state = booted(100, 30);
        type_text(&mut state, "?");
        let screen = render(&state);
        assert!(screen.contains("Keyboard shortcuts"));
        assert!(screen.contains("Ctrl+N") && screen.contains("New chat in this folder"));
        press(&mut state, "esc");
        assert!(!render(&state).contains("Keyboard shortcuts"));
        type_text(&mut state, "why?");
        assert!(!render(&state).contains("Keyboard shortcuts"));
    }
}

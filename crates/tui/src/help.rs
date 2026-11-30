use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::keymap::Keymap;
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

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
        CommandSpec::new("help.close", "Help: close the shortcuts"),
    ]
}

pub fn captures_input(state: &State) -> bool {
    state.open
}

enum Line {
    Section(&'static str),
    Key(String, &'static str),
}

fn lines(keymap: &Keymap) -> Vec<Line> {
    let bound = |id: &str, fallback: &str, what: &'static str| {
        Line::Key(
            ui::key_label(keymap, id).unwrap_or_else(|| fallback.into()),
            what,
        )
    };
    let literal = |key: &str, what: &'static str| Line::Key(key.into(), what);
    vec![
        Line::Section("Chat"),
        literal(
            "Enter",
            "Send (or queue while running). !cmd runs shell inline",
        ),
        literal("Alt+Enter", "Steer a running turn with the current input"),
        literal("Alt+Up", "Pop the last queued prompt back into the editor"),
        literal("Shift+Enter", "Add a line"),
        literal(
            "/",
            "Commands: /fork /rewind /compact /review /plan /fast /vim /clear",
        ),
        literal("@", "Mention a file"),
        literal("Up / Down", "Recall earlier prompts"),
        bound(
            "composer.searchHistory",
            "Ctrl+R",
            "Reverse search prompt history",
        ),
        bound(
            "composer.externalEditor",
            "Ctrl+G",
            "Edit prompt in $EDITOR",
        ),
        literal("Esc Esc", "Rewind conversation/code to a checkpoint"),
        literal("Esc", "Close a menu, decline a request, or stop a turn"),
        Line::Section("Chats & Navigation"),
        bound("session.new", "Ctrl+N", "New chat in this folder"),
        bound(
            "palette.open",
            "Ctrl+P",
            "Search chats, folders and commands",
        ),
        bound("sidebar.toggle", "Ctrl+B", "Show or hide the chats list"),
        bound(
            "focus.next",
            "F6",
            "Next pane: chats, history, prompt, shell",
        ),
        bound("focus.prev", "Shift+F6", "Previous pane"),
        bound("session.next", "Ctrl+Tab", "Next chat"),
        literal("Alt+1 … Alt+9", "Jump to a chat in the list"),
        Line::Section("Transcript & Modes"),
        bound(
            "transcript.toggleVerbose",
            "Alt+O",
            "Expand/collapse all tool outputs",
        ),
        bound(
            "transcript.toggleThinking",
            "Alt+T",
            "Show or hide thinking blocks",
        ),
        bound(
            "transcript.search",
            "Ctrl+F",
            "Search inside the transcript",
        ),
        bound("composer.cycleMode", "Alt+M", "Toggle build / plan mode"),
        bound("composer.model", "Alt+P", "Model picker"),
        bound("composer.permission", "Shift+Tab", "Permission mode picker"),
        bound("composer.fast", "Alt+F", "Toggle fast mode"),
        literal("/copy, /export", "Copy last response or export Markdown"),
        Line::Section("Inspectors & Tools"),
        bound(
            "inspector.context",
            "Alt+I",
            "Context window, tokens and cost",
        ),
        literal(
            "/mcp, /tasks",
            "MCP servers, subagents, /skills /memory /hooks /plugins /doctor",
        ),
        bound("git.branch", "Alt+B", "Switch or create Git branch"),
        literal("/commit, /pr", "Commit, push, PR, /worktree, /scripts"),
        literal("/accounts", "Connect Codex and Devin accounts"),
        literal("/status", "Usage limits for every account"),
        bound("terminal.toggle", "Ctrl+T", "Shell drawer"),
        bound("review.open", "Alt+G", "Review Git & session diffs"),
        bound("settings.open", "Ctrl+,", "Settings"),
        bound("app.quit", "Ctrl+Q", "Quit"),
    ]
}

fn bounds(area: Rect, count: usize) -> Rect {
    ui::centered(area, 76, u16::try_from(count + 3).unwrap_or(u16::MAX))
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
                buf.set_stringn(inner.x + 3, y, key, 16, cx.theme.fg(Role::Text));
                buf.set_stringn(
                    inner.x + 20,
                    y,
                    *what,
                    width.saturating_sub(20),
                    cx.theme.fg(Role::TextMuted),
                );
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
    use crate::testing::{booted, press, render, type_text};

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

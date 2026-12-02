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
        Line::Section("Chat & Steering"),
        literal("Enter", "Send / steer while running · !cmd · !!cmd local"),
        literal(
            "Tab",
            "Queue follow-up while running (completes / commands)",
        ),
        literal(
            "Alt+Up / Shift+←",
            "Pop queued prompt (Esc restores on cancel)",
        ),
        literal("Alt+Enter", "New line (also Shift+Enter or Ctrl+J)"),
        literal("/", "/tree /fork /clone /side /rewind /goal /cd /raw"),
        literal("/review", "Code review · /bug-catcher hunts for bugs"),
        bound(
            "composer.searchHistory",
            "Ctrl+R",
            "Search history (Ctrl+R/S) · Ctrl+G $EDITOR",
        ),
        literal(
            "Esc Esc · Ctrl+C",
            "Rewind/fork · Cancel/clear (2x Ctrl+C exits)",
        ),
        Line::Section("Chats & Navigation"),
        bound("session.new", "Ctrl+N", "New chat in this folder"),
        bound(
            "palette.open",
            "Ctrl+P",
            "Command palette (chats, folders, commands)",
        ),
        bound("sidebar.toggle", "Ctrl+B", "Show or hide the chats list"),
        bound(
            "session.tree",
            "Ctrl+Shift+T",
            "Session tree navigator (/tree)",
        ),
        literal(
            "Ctrl+Tab / Alt+←",
            "Next / prev chat (Alt+←/→ · Alt+1..9 · F6)",
        ),
        Line::Section("Models, Reasoning & Modes"),
        literal("Shift+Tab / Alt+M", "Toggle build / plan mode"),
        literal(
            "Alt+. / Alt+,",
            "Raise / lower reasoning (Shift+↑/↓ · Alt+E)",
        ),
        bound(
            "composer.model",
            "Alt+P",
            "Model picker (Alt+]/[ cycle /scoped-models)",
        ),
        bound(
            "accounts.switch",
            "Alt+S",
            "Switch account (/account [name] · Ctrl+Shift+A)",
        ),
        bound(
            "composer.permission",
            "Alt+A",
            "Permission mode picker · Alt+F fast mode",
        ),
        Line::Section("Transcript & Tools"),
        literal(
            "Ctrl+Up / Down",
            "Prev / next prompt (PgUp/Dn · Ctrl+Home/End)",
        ),
        bound(
            "transcript.search",
            "Ctrl+F",
            "Search transcript (Ctrl+Shift+F · Ctrl+G next)",
        ),
        literal(
            "Ctrl+X / Alt+C",
            "Copy last response (/copy for code blocks)",
        ),
        bound(
            "transcript.clearView",
            "Ctrl+L",
            "Clear view (keeps history) · Alt+R raw mode",
        ),
        bound(
            "transcript.toggleVerbose",
            "Alt+O",
            "Expand tools · Alt+T thinking blocks",
        ),
        bound(
            "inspector.context",
            "Alt+I",
            "Context/cost/session · /mcp /tasks /ps /skills /doctor",
        ),
        bound(
            "git.branch",
            "Alt+B",
            "Git branch (/commit /pr /worktree) · Alt+G diff",
        ),
        bound(
            "terminal.toggle",
            "Ctrl+T",
            "Split screen: open or close (Ctrl+Shift+G grid · Ctrl+Alt+D shell)",
        ),
        bound(
            "chat.toggle",
            "Ctrl+Shift+B",
            "Collapse/show side chat (/grid /spawn /broadcast)",
        ),
        bound(
            "settings.open",
            "Ctrl+,",
            "Settings (/keymap /theme /statusline /reload /warnings)",
        ),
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

    #[test]
    fn the_shortcuts_list_review_and_bug_catcher() {
        let mut state = booted(120, 40);
        type_text(&mut state, "?");
        let screen = render(&state);
        assert!(screen.contains("/review"));
        assert!(screen.contains("Code review · /bug-catcher hunts for bugs"));
    }
}

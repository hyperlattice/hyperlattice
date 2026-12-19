use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::i18n::{self, Key, Language};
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

fn lines(keymap: &Keymap, lang: Language) -> Vec<Line> {
    let tr = |key: Key| i18n::t(lang, key);
    let key =
        |id: &str, fallback: &str| ui::key_label(keymap, id).unwrap_or_else(|| fallback.into());
    let bound = |id: &str, fallback: &str, what: Key| Line::Key(key(id, fallback), tr(what));
    let both = |first: (&str, &str), second: (&str, &str), what: Key| {
        Line::Key(
            format!("{} / {}", key(first.0, first.1), key(second.0, second.1)),
            tr(what),
        )
    };
    let literal = |key: &str, what: Key| Line::Key(key.into(), tr(what));
    vec![
        Line::Section(tr(Key::HelpSectionPrompt)),
        literal("Enter", Key::HelpSendOrSteer),
        literal("Tab", Key::HelpQueueFollowUp),
        bound("composer.sendNext", "Ctrl+Enter", Key::HelpSendNextChat),
        literal("Alt+Enter", Key::HelpNewLine),
        literal("Alt+Up", Key::HelpEditLastQueued),
        bound("composer.queueInspect", "Alt+Q", Key::HelpInspectQueued),
        bound("composer.stash", "Ctrl+S", Key::HelpStashPrompt),
        bound(
            "composer.pasteInline",
            "Ctrl+Shift+V",
            Key::HelpPasteLargeInline,
        ),
        bound(
            "composer.steerQueued",
            "Ctrl+Enter",
            Key::HelpSteerOldestQueued,
        ),
        literal("/", Key::HelpSlashCommands),
        literal("!", Key::HelpRunShellCommand),
        bound(
            "composer.searchHistory",
            "Ctrl+R",
            Key::HelpSearchPromptHistory,
        ),
        bound(
            "composer.externalEditor",
            "Ctrl+G",
            Key::HelpEditInExternalEditor,
        ),
        literal("Esc", Key::HelpCloseOrCancel),
        Line::Section(tr(Key::HelpSectionChats)),
        bound("session.new", "Ctrl+N", Key::HelpNewChatInFolder),
        bound("palette.open", "Ctrl+P", Key::HelpFindChatsFoldersCommands),
        bound("sidebar.toggle", "Ctrl+B", Key::HelpToggleChatsList),
        bound("session.next", "Ctrl+Tab", Key::HelpReturnPreviousChat),
        bound(
            "session.unarchiveLast",
            "Ctrl+Shift+U",
            Key::HelpRestoreArchivedChat,
        ),
        both(
            ("session.next", "Alt+Right"),
            ("session.prev", "Alt+Left"),
            Key::HelpNextPrevChat,
        ),
        both(
            ("sidebar.moveSessionUp", "Alt+Up"),
            ("sidebar.moveSessionDown", "Alt+Down"),
            Key::HelpMoveChatUpDown,
        ),
        literal("Alt+1..9", Key::HelpJumpToChatByNumber),
        bound("session.tree", "Ctrl+Shift+T", Key::HelpConversationTree),
        literal("/handoff", Key::HelpHandoffToNode),
        Line::Section(tr(Key::HelpSectionSplitScreen)),
        literal("/spawn [--node host]", Key::HelpAddShellPane),
        bound("terminal.grid", "Ctrl+Shift+G", Key::HelpGridOfChats),
        bound("terminal.splitShell", "Ctrl+Alt+D", Key::HelpOpenShellPane),
        bound(
            "terminal.splitShellDown",
            "Ctrl+Alt+Shift+D",
            Key::HelpOpenShellPaneBelow,
        ),
        bound("chat.toggle", "Ctrl+Shift+B", Key::HelpToggleMainChat),
        bound("terminal.close", "Ctrl+W", Key::HelpCloseFocusedPane),
        bound("terminal.toggle", "Ctrl+T", Key::HelpShowHideSidePanel),
        bound("focus.next", "F6", Key::HelpFocusNextPane),
        literal("Ctrl+B v/-/h/j/k/l", Key::HelpPrefixSplitFocusTabs),
        literal("Ctrl+B g/m/t/r/[/w", Key::HelpPrefixOverlays),
        literal("Ctrl+B b/z/s · Mouse", Key::HelpPrefixRailZoomMouse),
        Line::Section(tr(Key::HelpSectionModelAndModes)),
        bound("composer.model", "Alt+P", Key::HelpChooseModel),
        both(
            ("composer.effortUp", "Alt+."),
            ("composer.effortDown", "Alt+,"),
            Key::HelpRaiseLowerReasoning,
        ),
        bound(
            "composer.cycleMode",
            "Shift+Tab",
            Key::HelpCycleBuildPlanMode,
        ),
        bound(
            "composer.permission",
            "Alt+A",
            Key::HelpChoosePermissionMode,
        ),
        bound("composer.fast", "Alt+F", Key::HelpToggleFastMode),
        bound("accounts.switch", "Alt+S", Key::HelpSwitchAccount),
        Line::Section(tr(Key::HelpSectionTranscript)),
        bound("transcript.search", "Ctrl+F", Key::HelpSearchTranscript),
        both(
            ("transcript.prevPrompt", "Ctrl+Up"),
            ("transcript.nextPrompt", "Ctrl+Down"),
            Key::HelpPrevNextPrompt,
        ),
        bound("transcript.copyLast", "Ctrl+X", Key::HelpCopyLastResponse),
        bound(
            "transcript.toggleVerbose",
            "Alt+O",
            Key::HelpExpandAllToolOutput,
        ),
        bound(
            "transcript.toggleThinking",
            "Alt+T",
            Key::HelpToggleThinking,
        ),
        bound(
            "transcript.toggleRaw",
            "Alt+R",
            Key::HelpPlainTextScrollback,
        ),
        bound(
            "transcript.clearView",
            "Ctrl+L",
            Key::HelpClearViewKeepHistory,
        ),
        Line::Section(tr(Key::HelpSectionWorkspace)),
        bound("review.open", "Alt+G", Key::HelpReviewGitChanges),
        bound("git.branch", "Alt+B", Key::HelpSwitchOrCreateBranch),
        bound("inspector.context", "Alt+I", Key::HelpContextAndTokenUse),
        bound("settings.open", "Ctrl+,", Key::HelpSettings),
        literal("?", Key::HelpThisList),
        bound("app.quit", "Ctrl+D", Key::HelpQuit),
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
    let count = lines(cx.keymap, cx.language).len();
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
    let lines = lines(cx.keymap, cx.language);
    let Some(inner) = ui::panel(
        bounds(area, lines.len()),
        buf,
        i18n::t(cx.language, Key::HelpTitle),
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
            i18n::t(cx.language, Key::HelpFooter),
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
        let mut state = booted(100, 64);
        type_text(&mut state, "?");
        let screen = render(&state);
        let mut seen = HashSet::new();
        for line in lines(&Keymap::defaults(), super::Language::English) {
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

use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::Command;
use crate::keymap::Keymap;
use crate::{paths, theme::Role, ui};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug)]
pub enum Msg {
    Mouse(MouseEvent),
}

const SIDEBAR_TOGGLE: &str = "[=]";

const BUTTONS: &[(&str, &str, bool)] = &[
    ("+ New", "session.new", true),
    ("Search", "palette.open", true),
    ("Accounts", "accounts.open", false),
    ("?", "help.open", false),
];

fn buttons(keymap: &Keymap, area: Rect) -> Vec<(Rect, String, &'static str)> {
    let labels: Vec<(String, &'static str)> = BUTTONS
        .iter()
        .map(|(label, command, show_key)| {
            let key = show_key
                .then(|| ui::key_label(keymap, command))
                .flatten()
                .filter(|_| area.width >= 110);
            let text = match key {
                Some(key) => format!(" {label} {key} "),
                None => format!(" {label} "),
            };
            (text, *command)
        })
        .collect();
    let total: u16 = labels.iter().map(|(text, _)| text.width() as u16 + 1).sum();
    if total > area.width / 2 {
        return Vec::new();
    }
    let mut x = area.right() - total;
    labels
        .into_iter()
        .map(|(text, command)| {
            let width = text.width() as u16;
            let rect = Rect::new(x, area.y, width, 1);
            x += width + 1;
            (rect, text, command)
        })
        .collect()
}

pub fn update(Msg::Mouse(mouse): Msg, cx: &UpdateCx) -> Vec<Action> {
    let area = cx.layout.header;
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
        return Vec::new();
    }
    let toggle = Rect::new(area.x + 1, area.y, SIDEBAR_TOGGLE.len() as u16, 1);
    if cx.layout.header_sidebar_toggle && ui::contains(toggle, mouse.column, mouse.row) {
        return vec![Action::Command(Command::new("sidebar.toggle"))];
    }
    if let Some(rect) = branch_rect(cx, area)
        && ui::contains(rect, mouse.column, mouse.row)
    {
        return vec![Action::Command(Command::new("git.branch"))];
    }
    buttons(cx.keymap, area)
        .into_iter()
        .find(|(rect, _, _)| ui::contains(*rect, mouse.column, mouse.row))
        .map(|(_, _, command)| Action::Command(Command::new(command)))
        .into_iter()
        .collect()
}

fn branch_rect(cx: &UpdateCx, area: Rect) -> Option<Rect> {
    let session = cx.model.active_session()?;
    let branch = session.branch.as_deref()?;
    let mut x = area.x + 1;
    if cx.layout.header_sidebar_toggle {
        x += SIDEBAR_TOGGLE.len() as u16 + 1;
    }
    x += session.title.width() as u16;
    if let Some(account) = cx.model.account(session.account) {
        x += 3 + account.display_name().width() as u16;
    }
    if cx.layout.show_project_badge {
        x += 3 + paths::display(&session.cwd).width() as u16;
    }
    x += 3;
    let label = if session.worktree {
        format!("{branch} [wt]")
    } else {
        branch.to_owned()
    };
    let width = label.width() as u16;
    let left_limit = buttons(cx.keymap, area)
        .first()
        .map_or(area.right(), |(rect, _, _)| rect.x);
    (x < left_limit).then(|| Rect::new(x, area.y, width.min(left_limit - x), 1))
}

pub fn view(cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    buf.set_style(area, cx.theme.pair(Role::TextMuted, Role::HeaderBg));
    let buttons = buttons(cx.keymap, area);
    let mut spans = vec![Span::raw(" ")];
    if cx.layout.header_sidebar_toggle {
        spans.push(Span::styled(SIDEBAR_TOGGLE, cx.theme.fg(Role::TextMuted)));
        spans.push(Span::raw(" "));
    }
    let session = cx.model.active_session();
    spans.push(Span::styled(
        session.map_or("Hyperlattice", |session| session.title.as_str()),
        cx.theme.fg(Role::HeaderTitle).add_modifier(Modifier::BOLD),
    ));
    let mut badge = |text: String| {
        spans.push(Span::styled(" · ", cx.theme.fg(Role::TextFaint)));
        spans.push(Span::styled(text, cx.theme.fg(Role::TextMuted)));
    };
    if let Some(session) = session {
        if let Some(account) = cx.model.account(session.account) {
            badge(account.display_name());
        }
        if cx.layout.show_project_badge {
            badge(paths::display(&session.cwd));
        }
        if let Some(branch) = &session.branch {
            if session.worktree {
                badge(format!("{branch} [wt]"));
            } else {
                badge(branch.clone());
            }
        }
    }
    let left = buttons
        .first()
        .map_or(area.width, |(rect, _, _)| rect.x.saturating_sub(area.x + 1));
    buf.set_line(area.x, area.y, &Line::from(spans), left);
    for (rect, text, _) in buttons {
        buf.set_stringn(
            rect.x,
            rect.y,
            text,
            usize::from(rect.width),
            cx.theme.pair(Role::Text, Role::SelectionBg),
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render};
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn click(column: u16, row: u16) -> Action {
        Action::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn the_header_toggle_reopens_the_sidebar() {
        let mut state = booted(100, 30);
        assert!(render(&state).starts_with(" [=] Workspace"));
        let effects = update(&mut state, click(2, 0));
        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert!(render(&state).starts_with(" Chats"));
        press(&mut state, "ctrl+b");
        assert!(render(&state).starts_with(" [=] Workspace"));
    }

    #[test]
    fn header_buttons_open_help_and_search() {
        let mut state = booted(120, 30);
        let screen = render(&state);
        let header = screen.lines().next().unwrap();
        assert!(header.contains("+ New") && header.contains("Search"));
        let help = header.chars().position(|c| c == '?').unwrap() as u16;
        update(&mut state, click(help, 0));
        assert!(render(&state).contains("Keyboard shortcuts"));
    }
}

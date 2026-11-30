use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::Command;
use crate::{theme::Role, ui};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

#[derive(Clone, Debug)]
pub enum Msg {
    Mouse(MouseEvent),
}

const SIDEBAR_TOGGLE: &str = "[=]";

pub fn update(Msg::Mouse(mouse): Msg, cx: &UpdateCx) -> Vec<Action> {
    let area = cx.layout.header;
    let toggle = Rect::new(area.x + 1, area.y, SIDEBAR_TOGGLE.len() as u16, 1);
    if cx.layout.header_sidebar_toggle
        && mouse.kind == MouseEventKind::Down(MouseButton::Left)
        && ui::contains(toggle, mouse.column, mouse.row)
    {
        return vec![Action::Command(Command::new("sidebar.toggle"))];
    }
    Vec::new()
}

pub fn view(cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    buf.set_style(area, cx.theme.pair(Role::TextMuted, Role::HeaderBg));
    let mut spans = vec![Span::raw(" ")];
    if cx.layout.header_sidebar_toggle {
        spans.push(Span::styled(SIDEBAR_TOGGLE, cx.theme.fg(Role::TextMuted)));
        spans.push(Span::raw(" "));
    }
    let session = cx.model.active_session();
    spans.push(Span::styled(
        session.map_or("Hyperlattice", |session| session.title.as_str()),
        cx.theme.fg(Role::HeaderTitle),
    ));
    let mut badge = |text: String| {
        spans.push(Span::styled(" · ", cx.theme.fg(Role::TextFaint)));
        spans.push(Span::styled(text, cx.theme.fg(Role::TextMuted)));
    };
    if let Some(session) = session {
        if cx.layout.show_project_badge
            && let Some(project) = cx.model.project(session.project)
        {
            badge(project.name.clone());
        }
        if let Some(account) = cx.model.account(session.account) {
            badge(format!(
                "{}/{}",
                account.provider.name().to_lowercase(),
                account.label
            ));
        }
        if let Some(branch) = &session.branch {
            badge(branch.clone());
        }
    }
    buf.set_line(area.x, area.y, &Line::from(spans), area.width);
}

#[cfg(test)]
mod tests {
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render};
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};

    #[test]
    fn the_header_toggle_reopens_the_sidebar() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};

        let mut state = booted(100, 30);
        press(&mut state, "ctrl+b");
        assert!(render(&state).starts_with(" [=] fix-auth-bug"));
        let effects = update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 2,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert!(render(&state).lines().next().unwrap().starts_with(" ▾ api"));
    }
}

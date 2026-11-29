use crate::app::{Action, UpdateCx, ViewCx};
use crate::theme::Role;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::MouseEvent;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

#[derive(Clone, Debug)]
pub enum Msg {
    Mouse(MouseEvent),
}

pub fn update(_msg: Msg, _cx: &UpdateCx) -> Vec<Action> {
    Vec::new()
}

pub fn view(cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    buf.set_style(area, cx.theme.pair(Role::TextMuted, Role::HeaderBg));
    let Some(session) = cx.model.active_session() else {
        buf.set_stringn(
            area.x + 1,
            area.y,
            "Hyperlattice",
            area.width as usize,
            cx.theme.fg(Role::HeaderTitle),
        );
        return;
    };
    let mut spans = Vec::new();
    if cx.layout.header_sidebar_toggle {
        spans.push(Span::styled("[=] ", cx.theme.fg(Role::TextMuted)));
    }
    spans.push(Span::styled(
        session.title.clone(),
        cx.theme.fg(Role::HeaderTitle),
    ));
    let mut badge = |text: String| {
        spans.push(Span::styled(" · ", cx.theme.fg(Role::TextFaint)));
        spans.push(Span::styled(text, cx.theme.fg(Role::TextMuted)));
    };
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
    buf.set_line(
        area.x + 1,
        area.y,
        &Line::from(spans),
        area.width.saturating_sub(1),
    );
}

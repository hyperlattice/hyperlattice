use crate::theme::{Role, Theme};
use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::widgets::{Block, Clear, Widget};

pub fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

pub fn panel(area: Rect, buf: &mut Buffer, title: &str, theme: &Theme) -> Option<Rect> {
    Clear.render(area, buf);
    let block = Block::bordered()
        .title(format!(" {title} "))
        .border_style(theme.fg(Role::OverlayBorder))
        .style(theme.pair(Role::Text, Role::OverlayBg));
    let inner = block.inner(area);
    block.render(area, buf);
    (!inner.is_empty()).then_some(inner)
}

pub fn contains(area: Rect, column: u16, row: u16) -> bool {
    area.contains(Position::new(column, row))
}

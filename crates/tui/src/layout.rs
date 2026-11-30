use ratatui::layout::Rect;

pub const SIDEBAR_WIDTH: u16 = 32;
pub const MIN_CHAT_WITH_SIDEBAR: u16 = 46;
pub const TOGGLE_CHAT_WIDTH: u16 = 58;
pub const PROJECT_BADGE_MIN_WIDTH: u16 = 140;
pub const MAX_COMPOSER_LINES: u16 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutInput {
    pub width: u16,
    pub height: u16,
    pub sidebar_open: bool,
    pub terminal_open: bool,
    pub terminal_height: u16,
    pub composer_lines: u16,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FooterLabels {
    pub reasoning: bool,
    pub model: bool,
    pub mode: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub area: Rect,
    pub sidebar: Option<Rect>,
    pub sidebar_can_open: bool,
    pub header_sidebar_toggle: bool,
    pub show_project_badge: bool,
    pub header: Rect,
    pub transcript: Rect,
    pub composer: Rect,
    pub footer: Rect,
    pub terminal: Option<Rect>,
    pub footer_labels: FooterLabels,
}

pub fn compute(input: &LayoutInput) -> Layout {
    let LayoutInput { width, height, .. } = *input;
    let chat_with_sidebar = width.saturating_sub(SIDEBAR_WIDTH);
    let sidebar_can_open = chat_with_sidebar >= MIN_CHAT_WITH_SIDEBAR;
    let sidebar_shown = sidebar_can_open && input.sidebar_open;
    let sidebar_width = if sidebar_shown { SIDEBAR_WIDTH } else { 0 };
    let chat_x = sidebar_width;
    let chat_width = width - sidebar_width;

    let header_height = 1.min(height);
    let footer_height = 1.min(height - header_height);
    let composer_height = (input.composer_lines.clamp(1, MAX_COMPOSER_LINES) + 1)
        .min(height - header_height - footer_height);
    let body = height - header_height - footer_height - composer_height;
    let terminal_height = if input.terminal_open {
        input.terminal_height.clamp(3, 40).min(body / 2)
    } else {
        0
    };
    let transcript_height = body - terminal_height;

    let row = |y: u16, row_height: u16| Rect::new(chat_x, y, chat_width, row_height);
    let transcript_y = header_height;
    let composer_y = transcript_y + transcript_height;
    let footer_y = composer_y + composer_height;
    let terminal_y = footer_y + footer_height;

    Layout {
        area: Rect::new(0, 0, width, height),
        sidebar: sidebar_shown.then(|| Rect::new(0, 0, SIDEBAR_WIDTH, height)),
        sidebar_can_open,
        header_sidebar_toggle: sidebar_can_open
            && (!sidebar_shown || chat_with_sidebar < TOGGLE_CHAT_WIDTH),
        show_project_badge: width >= PROJECT_BADGE_MIN_WIDTH,
        header: row(0, header_height),
        transcript: row(transcript_y, transcript_height),
        composer: row(composer_y, composer_height),
        footer: row(footer_y, footer_height),
        terminal: (terminal_height > 0).then(|| row(terminal_y, terminal_height)),
        footer_labels: FooterLabels {
            reasoning: chat_width >= 72,
            model: chat_width >= 60,
            mode: chat_width >= 50,
        },
    }
}

pub(crate) fn terminal_panes(area: Rect, count: usize) -> impl Iterator<Item = Rect> {
    let count = count.min(usize::from(area.width)) as u16;
    (0..count).map(move |index| {
        let divider = |i| ((u32::from(area.width) * u32::from(i)) / u32::from(count)) as u16;
        let left = divider(index);
        let right = divider(index + 1);
        let gap = u16::from(index + 1 < count && right - left > 1);
        let title = area.height.min(1);
        Rect::new(
            area.x + left,
            area.y + title,
            right - left - gap,
            area.height - title,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(width: u16) -> LayoutInput {
        LayoutInput {
            width,
            height: 40,
            sidebar_open: true,
            terminal_open: false,
            terminal_height: 12,
            composer_lines: 1,
        }
    }

    #[test]
    fn sidebar_cannot_open_when_chat_would_be_under_46_columns() {
        let layout = compute(&input(77));
        assert_eq!(layout.sidebar, None);
        assert!(!layout.sidebar_can_open);
        assert!(!layout.header_sidebar_toggle);
        assert_eq!(layout.transcript.width, 77);
    }

    #[test]
    fn sidebar_is_32_columns_and_follows_the_preference() {
        let open = compute(&input(100));
        assert_eq!(open.sidebar.map(|rect| rect.width), Some(32));
        assert_eq!(open.transcript.x, 32);
        let closed = compute(&LayoutInput {
            sidebar_open: false,
            ..input(100)
        });
        assert_eq!(closed.sidebar, None);
        assert!(closed.header_sidebar_toggle);
    }

    #[test]
    fn header_shows_a_toggle_when_chat_is_under_58_columns() {
        assert!(compute(&input(89)).header_sidebar_toggle);
        assert!(!compute(&input(90)).header_sidebar_toggle);
    }

    #[test]
    fn project_badge_needs_140_columns() {
        assert!(!compute(&input(139)).show_project_badge);
        assert!(compute(&input(140)).show_project_badge);
    }

    #[test]
    fn rows_fill_the_height_without_overlap() {
        for height in 0..30 {
            for terminal_open in [false, true] {
                let layout = compute(&LayoutInput {
                    height,
                    terminal_open,
                    composer_lines: 3,
                    ..input(120)
                });
                let terminal = layout.terminal.map_or(0, |rect| rect.height);
                let used = layout.header.height
                    + layout.transcript.height
                    + layout.composer.height
                    + layout.footer.height
                    + terminal;
                assert_eq!(used, height);
            }
        }
    }
}

use ratatui::layout::{Margin, Rect};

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

pub(crate) fn chat_width(width: u16, sidebar_open: bool) -> u16 {
    if sidebar_open && width >= SIDEBAR_WIDTH + MIN_CHAT_WITH_SIDEBAR {
        width - SIDEBAR_WIDTH
    } else {
        width
    }
}

pub fn compute(input: &LayoutInput) -> Layout {
    let LayoutInput { width, height, .. } = *input;
    let chat_with_sidebar = width.saturating_sub(SIDEBAR_WIDTH);
    let sidebar_can_open = chat_with_sidebar >= MIN_CHAT_WITH_SIDEBAR;
    let chat_width = chat_width(width, input.sidebar_open);
    let chat_x = width - chat_width;
    let sidebar_shown = chat_x > 0;

    let header_height = 1.min(height);
    let footer_height = 1.min(height - header_height);
    let composer_height = (input.composer_lines.clamp(1, MAX_COMPOSER_LINES) + 2)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SplitAxis {
    Columns,
    Rows,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone)]
pub(crate) enum Splits<T> {
    Pane(T),
    Pair(SplitAxis, Box<Self>, Box<Self>),
}

impl<T: Copy + Eq> Splits<T> {
    pub(crate) fn split(&mut self, active: T, new: T, axis: SplitAxis) {
        match self {
            Self::Pane(id) if *id == active => {
                *self = Self::Pair(
                    axis,
                    Box::new(Self::Pane(active)),
                    Box::new(Self::Pane(new)),
                );
            }
            Self::Pair(_, first, second) => {
                first.split(active, new, axis);
                second.split(active, new, axis);
            }
            Self::Pane(_) => {}
        }
    }

    pub(crate) fn without(self, closed: T) -> Option<Self> {
        match self {
            Self::Pane(id) => (id != closed).then_some(Self::Pane(id)),
            Self::Pair(axis, first, second) => {
                match (first.without(closed), second.without(closed)) {
                    (Some(first), Some(second)) => {
                        Some(Self::Pair(axis, Box::new(first), Box::new(second)))
                    }
                    (remaining, None) | (None, remaining) => remaining,
                }
            }
        }
    }

    fn place(&self, area: Rect, regions: &mut TerminalRegions<T>) {
        match self {
            Self::Pane(id) => regions.panes.push((*id, area)),
            Self::Pair(axis, first, second) => {
                let (first_area, divider, second_area) = split_areas(area, *axis);
                regions.dividers.push((*axis, divider));
                first.place(first_area, regions);
                second.place(second_area, regions);
            }
        }
    }
}

pub(crate) struct TerminalRegions<T> {
    pub panes: Vec<(T, Rect)>,
    pub dividers: Vec<(SplitAxis, Rect)>,
}

fn split_areas(area: Rect, axis: SplitAxis) -> (Rect, Rect, Rect) {
    let length = match axis {
        SplitAxis::Columns => area.width,
        SplitAxis::Rows => area.height,
    };
    let gap = u16::from(length >= 3);
    let first = (length - gap).div_ceil(2);
    let second = length - gap - first;
    let slice = |start, size| match axis {
        SplitAxis::Columns => Rect::new(area.x + start, area.y, size, area.height),
        SplitAxis::Rows => Rect::new(area.x, area.y + start, area.width, size),
    };
    (
        slice(0, first),
        slice(first, gap),
        slice(first + gap, second),
    )
}

pub(crate) fn terminal_regions<T: Copy + Eq>(
    area: Rect,
    splits: &Splits<T>,
    active: T,
    zoomed: bool,
) -> TerminalRegions<T> {
    let title = area.height.min(1);
    let content = Rect::new(area.x, area.y + title, area.width, area.height - title);
    let mut regions = TerminalRegions {
        panes: Vec::new(),
        dividers: Vec::new(),
    };
    if !zoomed {
        splits.place(content, &mut regions);
    }
    if !regions
        .panes
        .iter()
        .any(|(id, rect)| *id == active && !rect.is_empty())
    {
        regions.panes = vec![(active, content)];
        regions.dividers.clear();
    }
    regions
}

pub(crate) fn terminal_neighbor<T: Copy + Eq>(
    panes: &[(T, Rect)],
    active: T,
    direction: Direction,
) -> Option<T> {
    let current = panes.iter().find(|(id, _)| *id == active)?.1;
    let overlaps = |a, b, c, d| a < d && c < b;
    panes
        .iter()
        .filter(|(id, rect)| *id != active && !rect.is_empty())
        .filter_map(|(id, rect)| {
            let (gap, aligned, offset) = match direction {
                Direction::Left => (
                    current.x.checked_sub(rect.right()),
                    overlaps(current.y, current.bottom(), rect.y, rect.bottom()),
                    current.y.abs_diff(rect.y),
                ),
                Direction::Right => (
                    rect.x.checked_sub(current.right()),
                    overlaps(current.y, current.bottom(), rect.y, rect.bottom()),
                    current.y.abs_diff(rect.y),
                ),
                Direction::Up => (
                    current.y.checked_sub(rect.bottom()),
                    overlaps(current.x, current.right(), rect.x, rect.right()),
                    current.x.abs_diff(rect.x),
                ),
                Direction::Down => (
                    rect.y.checked_sub(current.bottom()),
                    overlaps(current.x, current.right(), rect.x, rect.right()),
                    current.x.abs_diff(rect.x),
                ),
            };
            aligned.then_some((gap?, offset, *id))
        })
        .min_by_key(|(gap, offset, _)| (*gap, *offset))
        .map(|(_, _, id)| id)
}

pub(crate) fn terminal_tabs(
    area: Rect,
    count: usize,
    active: usize,
) -> impl Iterator<Item = (usize, Rect)> {
    let shown = count.min(usize::from(area.width.saturating_sub(54) / 5));
    let shown = if count > 1 { shown } else { 0 };
    let start = (active + 1).saturating_sub(shown).min(count - shown);
    let x = area.right() - shown as u16 * 5;
    (start..start + shown)
        .enumerate()
        .map(move |(index, tab)| (tab, Rect::new(x + index as u16 * 5, area.y, 5, 1)))
}

pub(crate) fn review_body(area: Rect) -> Rect {
    let inner = area.inner(Margin::new(1, 1));
    Rect::new(
        inner.x,
        inner.y,
        inner.width,
        inner.height.saturating_sub(1),
    )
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

use ratatui::layout::{Margin, Rect};

pub const SIDEBAR_WIDTH: u16 = 32;
pub const MIN_CHAT_WITH_SIDEBAR: u16 = 46;
pub const MIN_SIDE_CHAT_WIDTH: u16 = 34;
pub const MIN_RIGHT_TERMINAL_WIDTH: u16 = 34;
pub const TOGGLE_CHAT_WIDTH: u16 = 58;
pub const PROJECT_BADGE_MIN_WIDTH: u16 = 140;
pub const MAX_COMPOSER_LINES: u16 = 8;
pub const MAX_CHAT_WIDTH: u16 = 112;
pub const HEADER_RULE_MIN_HEIGHT: u16 = 16;
pub const FRAMED_COMPOSER_MIN_WIDTH: u16 = 40;
pub const FRAMED_COMPOSER_MIN_TRANSCRIPT: u16 = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TerminalDock {
    #[default]
    Bottom,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutInput {
    pub width: u16,
    pub height: u16,
    pub sidebar_open: bool,
    pub chat_open: bool,
    pub terminal_open: bool,
    pub side_chat_width: Option<u16>,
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
    pub chat_shown: bool,
    pub terminal_dock: TerminalDock,
    pub header: Rect,
    pub transcript: Rect,
    pub composer: Rect,
    pub composer_framed: bool,
    pub input: Rect,
    pub controls: Rect,
    pub footer: Rect,
    pub terminal: Option<Rect>,
    pub footer_labels: FooterLabels,
}

pub(crate) fn workspace_width(width: u16, sidebar_open: bool) -> u16 {
    if sidebar_open && width >= SIDEBAR_WIDTH + MIN_CHAT_WITH_SIDEBAR {
        width - SIDEBAR_WIDTH
    } else {
        width
    }
}

fn fits_side_by_side(workspace: u16) -> bool {
    workspace >= MIN_SIDE_CHAT_WIDTH + MIN_RIGHT_TERMINAL_WIDTH
}

fn side_chat_width(workspace: u16, preferred: Option<u16>) -> u16 {
    preferred
        .unwrap_or(workspace / 2)
        .clamp(MIN_SIDE_CHAT_WIDTH, workspace - MIN_RIGHT_TERMINAL_WIDTH)
}

pub(crate) fn chat_width(
    width: u16,
    sidebar_open: bool,
    chat_open: bool,
    terminal_open: bool,
    side_chat: Option<u16>,
) -> u16 {
    let workspace = workspace_width(width, sidebar_open);
    if !chat_open && terminal_open {
        return 0;
    }
    if terminal_open && fits_side_by_side(workspace) {
        return side_chat_width(workspace, side_chat);
    }
    main_column(workspace, workspace < width).1
}

fn main_column(workspace: u16, beside_sidebar: bool) -> (u16, u16) {
    let margin = if workspace >= MIN_CHAT_WITH_SIDEBAR {
        2
    } else {
        0
    };
    let width = workspace - margin;
    if beside_sidebar {
        (margin / 2, width)
    } else {
        let width = width.min(MAX_CHAT_WIDTH);
        ((workspace - width) / 2, width)
    }
}

pub fn compute(input: &LayoutInput) -> Layout {
    let LayoutInput { width, height, .. } = *input;
    let chat_with_sidebar = width.saturating_sub(SIDEBAR_WIDTH);
    let sidebar_can_open = chat_with_sidebar >= MIN_CHAT_WITH_SIDEBAR;
    let workspace_w = workspace_width(width, input.sidebar_open);
    let workspace_x = width - workspace_w;
    let sidebar_shown = workspace_x > 0;

    let header_height = if height >= HEADER_RULE_MIN_HEIGHT {
        2
    } else {
        1.min(height)
    };
    let body_y = header_height;
    let body_h = height - header_height;

    if !input.chat_open && input.terminal_open {
        return Layout {
            area: Rect::new(0, 0, width, height),
            sidebar: sidebar_shown.then(|| Rect::new(0, 0, SIDEBAR_WIDTH, height)),
            sidebar_can_open,
            header_sidebar_toggle: sidebar_can_open
                && (!sidebar_shown || chat_with_sidebar < TOGGLE_CHAT_WIDTH),
            show_project_badge: width >= PROJECT_BADGE_MIN_WIDTH,
            chat_shown: false,
            terminal_dock: TerminalDock::Right,
            header: Rect::new(workspace_x, 0, workspace_w, header_height),
            transcript: Rect::default(),
            composer: Rect::default(),
            composer_framed: false,
            input: Rect::default(),
            controls: Rect::default(),
            footer: Rect::default(),
            terminal: (body_h > 0 && workspace_w > 0)
                .then(|| Rect::new(workspace_x, body_y, workspace_w, body_h)),
            footer_labels: FooterLabels::default(),
        };
    }

    let side_by_side = input.terminal_open && fits_side_by_side(workspace_w);

    let (chat_x, chat_w) = if side_by_side {
        (
            workspace_x,
            side_chat_width(workspace_w, input.side_chat_width),
        )
    } else {
        let (offset, width) = main_column(workspace_w, sidebar_shown);
        (workspace_x + offset, width)
    };
    let lines = input.composer_lines.clamp(1, MAX_COMPOSER_LINES);
    let footer_height = if composer_size(chat_w, body_h, lines).0 {
        0
    } else {
        1.min(body_h)
    };
    let rest = body_h - footer_height;
    let (composer_framed, composer_height) = composer_size(chat_w, rest, lines);
    let body = rest - composer_height;
    let bottom_terminal_height = if input.terminal_open && !side_by_side {
        input.terminal_height.clamp(3, 40).min(body / 2)
    } else {
        0
    };
    let transcript_height = body - bottom_terminal_height;

    let chat_row = |y: u16, row_height: u16| Rect::new(chat_x, y, chat_w, row_height);
    let transcript_y = body_y;
    let composer_y = transcript_y + transcript_height;
    let footer_y = composer_y + composer_height;
    let terminal_y = footer_y + footer_height;
    let composer = chat_row(composer_y, composer_height);
    let (input_area, controls) = composer_parts(composer, composer_framed, lines);
    let terminal = if side_by_side {
        let term_w = workspace_w - chat_w;
        (body_h > 0 && term_w > 0).then(|| Rect::new(chat_x + chat_w, body_y, term_w, body_h))
    } else {
        (bottom_terminal_height > 0)
            .then(|| Rect::new(workspace_x, terminal_y, workspace_w, bottom_terminal_height))
    };

    Layout {
        area: Rect::new(0, 0, width, height),
        sidebar: sidebar_shown.then(|| Rect::new(0, 0, SIDEBAR_WIDTH, height)),
        sidebar_can_open,
        header_sidebar_toggle: sidebar_can_open
            && (!sidebar_shown || chat_with_sidebar < TOGGLE_CHAT_WIDTH),
        show_project_badge: width >= PROJECT_BADGE_MIN_WIDTH,
        chat_shown: true,
        terminal_dock: if side_by_side {
            TerminalDock::Right
        } else {
            TerminalDock::Bottom
        },
        header: Rect::new(workspace_x, 0, workspace_w, header_height),
        transcript: chat_row(transcript_y, transcript_height),
        composer,
        composer_framed,
        input: input_area,
        controls,
        footer: chat_row(footer_y, footer_height),
        terminal,
        footer_labels: footer_labels(chat_w),
    }
}

fn composer_size(width: u16, room: u16, lines: u16) -> (bool, u16) {
    let framed =
        width >= FRAMED_COMPOSER_MIN_WIDTH && room >= lines + 4 + FRAMED_COMPOSER_MIN_TRANSCRIPT;
    let height = if framed {
        lines + 4
    } else {
        (lines + 2).min(room)
    };
    (framed, height)
}

fn composer_parts(composer: Rect, framed: bool, lines: u16) -> (Rect, Rect) {
    let inset = |y: u16, h: u16| Rect::new(composer.x + 2, y, composer.width.saturating_sub(4), h);
    if framed {
        (
            inset(composer.y + 1, lines),
            inset(composer.y + lines + 2, 1),
        )
    } else {
        (composer.inner(Margin::new(1, 1)), Rect::default())
    }
}

fn footer_labels(width: u16) -> FooterLabels {
    FooterLabels {
        reasoning: width >= 72,
        model: width >= 60,
        mode: width >= 50,
    }
}

pub fn surface(base: &Layout, pane: Rect, composer_lines: u16) -> Layout {
    let lines = composer_lines.clamp(1, MAX_COMPOSER_LINES);
    let (composer_framed, composer_height) = composer_size(pane.width, pane.height, lines);
    let transcript = Rect::new(pane.x, pane.y, pane.width, pane.height - composer_height);
    let composer = Rect::new(pane.x, transcript.bottom(), pane.width, composer_height);
    let (input, controls) = composer_parts(composer, composer_framed, lines);
    Layout {
        sidebar: None,
        header_sidebar_toggle: false,
        show_project_badge: false,
        chat_shown: true,
        header: Rect::default(),
        transcript,
        composer,
        composer_framed,
        input,
        controls,
        footer: Rect::default(),
        terminal: None,
        footer_labels: footer_labels(pane.width),
        ..*base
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
    pub(crate) fn grid(panes: &[T]) -> Option<Self> {
        fn chain<T: Copy>(items: &[T], axis: SplitAxis) -> Option<Splits<T>> {
            match items {
                [] => None,
                [only] => Some(Splits::Pane(*only)),
                _ => {
                    let mid = items.len().div_ceil(2);
                    Some(Splits::Pair(
                        axis,
                        Box::new(chain(&items[..mid], axis)?),
                        Box::new(chain(&items[mid..], axis)?),
                    ))
                }
            }
        }
        match panes.len() {
            0 => None,
            1 => Some(Self::Pane(panes[0])),
            2 => chain(panes, SplitAxis::Columns),
            3 => Some(Self::Pair(
                SplitAxis::Columns,
                Box::new(Self::Pane(panes[0])),
                Box::new(Self::Pair(
                    SplitAxis::Rows,
                    Box::new(Self::Pane(panes[1])),
                    Box::new(Self::Pane(panes[2])),
                )),
            )),
            4..=6 => {
                let top = panes.len().div_ceil(2);
                Some(Self::Pair(
                    SplitAxis::Rows,
                    Box::new(chain(&panes[..top], SplitAxis::Columns)?),
                    Box::new(chain(&panes[top..], SplitAxis::Columns)?),
                ))
            }
            _ => {
                let row1 = panes.len().div_ceil(3);
                let rem = panes.len() - row1;
                let row2 = rem.div_ceil(2);
                let r1 = chain(&panes[..row1], SplitAxis::Columns)?;
                let r2 = chain(&panes[row1..row1 + row2], SplitAxis::Columns)?;
                let r3 = chain(&panes[row1 + row2..], SplitAxis::Columns)?;
                Some(Self::Pair(
                    SplitAxis::Rows,
                    Box::new(r1),
                    Box::new(Self::Pair(SplitAxis::Rows, Box::new(r2), Box::new(r3))),
                ))
            }
        }
    }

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
    left_border: bool,
) -> TerminalRegions<T> {
    let title = area.height.min(1);
    let left = u16::from(left_border && area.width > 1);
    let content = Rect::new(
        area.x + left,
        area.y + title,
        area.width - left,
        area.height - title,
    );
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
            chat_open: true,
            terminal_open: false,
            side_chat_width: None,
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
        assert_eq!(
            layout.transcript,
            Rect::new(1, 2, 75, layout.transcript.height)
        );
    }

    #[test]
    fn sidebar_is_32_columns_and_follows_the_preference() {
        let open = compute(&input(100));
        assert_eq!(open.sidebar.map(|rect| rect.width), Some(32));
        assert_eq!(open.transcript.x, 33);
        let closed = compute(&LayoutInput {
            sidebar_open: false,
            ..input(100)
        });
        assert_eq!(closed.sidebar, None);
        assert!(closed.header_sidebar_toggle);
    }

    #[test]
    fn beside_the_sidebar_the_chat_fills_the_workspace_and_alone_it_is_centered() {
        let layout = compute(&input(200));
        assert_eq!(layout.header, Rect::new(32, 0, 168, 2));
        assert_eq!((layout.transcript.x, layout.transcript.width), (33, 166));
        assert_eq!((layout.composer.x, layout.composer.width), (33, 166));
        assert_eq!((layout.footer.x, layout.footer.width), (33, 166));
        assert_eq!(
            chat_width(200, true, true, false, None),
            layout.transcript.width
        );
        let alone = compute(&LayoutInput {
            sidebar_open: false,
            ..input(200)
        });
        assert_eq!((alone.transcript.x, alone.transcript.width), (44, 112));
        assert_eq!(chat_width(200, false, true, false, None), 112);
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
    fn a_tall_chat_frames_the_composer_with_its_controls_inside() {
        let layout = compute(&input(100));
        assert!(layout.composer_framed);
        assert_eq!(layout.header.height, 2);
        assert_eq!(layout.composer.height, 5);
        assert_eq!(layout.input, Rect::new(35, layout.composer.y + 1, 62, 1));
        assert_eq!(layout.controls.y, layout.composer.bottom() - 2);
        assert_eq!(layout.footer.y, layout.composer.bottom());
        let short = compute(&LayoutInput {
            height: 10,
            ..input(100)
        });
        assert!(!short.composer_framed);
        assert!(short.controls.is_empty());
    }

    #[test]
    fn rows_fill_the_height_without_overlap() {
        for height in 0..30 {
            for terminal_open in [false, true] {
                let layout = compute(&LayoutInput {
                    height,
                    terminal_open,
                    composer_lines: 3,
                    ..input(60)
                });
                let terminal = layout
                    .terminal
                    .filter(|_| layout.terminal_dock == TerminalDock::Bottom)
                    .map_or(0, |rect| rect.height);
                let used = layout.header.height
                    + layout.transcript.height
                    + layout.composer.height
                    + layout.footer.height
                    + terminal;
                assert_eq!(used, height);
            }
        }
    }

    #[test]
    fn panes_open_side_by_side_on_the_right_half_and_the_split_follows_a_drag() {
        let split = compute(&LayoutInput {
            width: 140,
            height: 40,
            sidebar_open: false,
            chat_open: true,
            terminal_open: true,
            side_chat_width: None,
            terminal_height: 12,
            composer_lines: 1,
        });
        assert!(split.chat_shown);
        assert_eq!(split.terminal_dock, TerminalDock::Right);
        let term = split.terminal.expect("right terminal visible");
        assert_eq!(split.transcript.x + split.transcript.width, term.x);
        assert_eq!((split.transcript.width, term.width), (70, 70));
        assert_eq!(term.x + term.width, 140);
        assert_eq!(term.y, split.header.bottom());
        assert_eq!(term.bottom(), 40);

        let dragged = compute(&LayoutInput {
            terminal_open: true,
            side_chat_width: Some(60),
            ..input(140)
        });
        assert_eq!(dragged.transcript.width, 60);
        assert_eq!(dragged.terminal.unwrap().width, 140 - SIDEBAR_WIDTH - 60);
        let clamp = |width| {
            compute(&LayoutInput {
                terminal_open: true,
                side_chat_width: Some(width),
                ..input(140)
            })
        };
        assert_eq!(clamp(1).transcript.width, MIN_SIDE_CHAT_WIDTH);
        assert_eq!(clamp(500).terminal.unwrap().width, MIN_RIGHT_TERMINAL_WIDTH);

        let narrow = compute(&LayoutInput {
            terminal_open: true,
            ..input(60)
        });
        assert_eq!(narrow.terminal_dock, TerminalDock::Bottom);

        let collapsed = compute(&LayoutInput {
            width: 140,
            height: 40,
            sidebar_open: true,
            chat_open: false,
            terminal_open: true,
            side_chat_width: None,
            terminal_height: 12,
            composer_lines: 1,
        });
        assert!(!collapsed.chat_shown);
        assert!(collapsed.transcript.is_empty());
        assert!(collapsed.composer.is_empty());
        let term = collapsed.terminal.expect("full workspace terminal");
        assert_eq!(term.x, SIDEBAR_WIDTH);
        assert_eq!(term.width, 140 - SIDEBAR_WIDTH);
        assert_eq!(term.bottom(), 40);

        let ids = [1u8, 2, 3, 4];
        let grid = Splits::grid(&ids).unwrap();
        let regions = terminal_regions(term, &grid, 1, false, false);
        assert_eq!(regions.panes.len(), 4);
        assert!(regions.panes.iter().all(|(_, r)| !r.is_empty()));
    }
}

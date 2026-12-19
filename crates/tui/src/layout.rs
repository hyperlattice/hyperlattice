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

    let workspace = Layout {
        area: Rect::new(0, 0, width, height),
        sidebar: sidebar_shown.then(|| Rect::new(0, 0, SIDEBAR_WIDTH, height)),
        sidebar_can_open,
        header_sidebar_toggle: sidebar_can_open
            && (!sidebar_shown || chat_with_sidebar < TOGGLE_CHAT_WIDTH),
        show_project_badge: width >= PROJECT_BADGE_MIN_WIDTH,
        header: Rect::new(workspace_x, 0, workspace_w, header_height),
        ..Layout::default()
    };
    if !input.chat_open && input.terminal_open {
        return Layout {
            terminal_dock: TerminalDock::Right,
            terminal: (body_h > 0 && workspace_w > 0)
                .then(|| Rect::new(workspace_x, body_y, workspace_w, body_h)),
            ..workspace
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
        chat_shown: true,
        terminal_dock: if side_by_side {
            TerminalDock::Right
        } else {
            TerminalDock::Bottom
        },
        transcript: chat_row(transcript_y, transcript_height),
        composer,
        composer_framed,
        input: input_area,
        controls,
        footer: chat_row(footer_y, footer_height),
        terminal,
        ..workspace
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
    Pair {
        axis: SplitAxis,
        first: Box<Self>,
        second: Box<Self>,
        first_weight: u16,
        second_weight: u16,
    },
}

impl<T: Copy + Eq> Splits<T> {
    fn pair(
        axis: SplitAxis,
        first: Self,
        second: Self,
        first_weight: u16,
        second_weight: u16,
    ) -> Self {
        Self::Pair {
            axis,
            first: Box::new(first),
            second: Box::new(second),
            first_weight,
            second_weight,
        }
    }

    pub(crate) fn grid(panes: &[T]) -> Option<Self> {
        let root = panes.len().isqrt();
        let columns = if root * root == panes.len() {
            root
        } else {
            root + 1
        };
        Self::grid_with_columns(panes, columns)
    }

    pub(crate) fn grid_with_columns(panes: &[T], columns: usize) -> Option<Self> {
        fn chain<T: Copy + Eq>(items: &[T], axis: SplitAxis) -> Option<Splits<T>> {
            match items {
                [] => None,
                [only] => Some(Splits::Pane(*only)),
                _ => {
                    let mid = items.len().div_ceil(2);
                    Some(Splits::pair(
                        axis,
                        chain(&items[..mid], axis)?,
                        chain(&items[mid..], axis)?,
                        mid as u16,
                        (items.len() - mid) as u16,
                    ))
                }
            }
        }
        fn rows<T: Copy + Eq>(items: &[T], columns: usize) -> Option<Splits<T>> {
            if items.len() <= columns {
                return chain(items, SplitAxis::Columns);
            }
            let rest = &items[columns..];
            Some(Splits::pair(
                SplitAxis::Rows,
                chain(&items[..columns], SplitAxis::Columns)?,
                rows(rest, columns)?,
                1,
                rest.len().div_ceil(columns) as u16,
            ))
        }
        match panes.len() {
            0 => None,
            1 => Some(Self::Pane(panes[0])),
            2 => chain(panes, SplitAxis::Columns),
            3 => Some(Self::pair(
                SplitAxis::Columns,
                Self::Pane(panes[0]),
                Self::pair(
                    SplitAxis::Rows,
                    Self::Pane(panes[1]),
                    Self::Pane(panes[2]),
                    1,
                    1,
                ),
                1,
                1,
            )),
            _ => rows(panes, columns.max(1)),
        }
    }

    pub(crate) fn split(&mut self, active: T, new: T, axis: SplitAxis) {
        match self {
            Self::Pane(id) if *id == active => {
                *self = Self::pair(axis, Self::Pane(active), Self::Pane(new), 1, 1);
            }
            Self::Pair { first, second, .. } => {
                first.split(active, new, axis);
                second.split(active, new, axis);
            }
            Self::Pane(_) => {}
        }
    }

    pub(crate) fn ids(&self, out: &mut Vec<T>) {
        match self {
            Self::Pane(id) => out.push(*id),
            Self::Pair { first, second, .. } => {
                first.ids(out);
                second.ids(out);
            }
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Pane(_) => 1,
            Self::Pair { first, second, .. } => first.len() + second.len(),
        }
    }

    pub(crate) fn without(self, closed: T) -> Option<Self> {
        match self {
            Self::Pane(id) => (id != closed).then_some(Self::Pane(id)),
            Self::Pair {
                axis,
                first,
                second,
                first_weight,
                second_weight,
            } => match (first.without(closed), second.without(closed)) {
                (Some(first), Some(second)) => {
                    Some(Self::pair(axis, first, second, first_weight, second_weight))
                }
                (remaining, None) | (None, remaining) => remaining,
            },
        }
    }

    fn min_length(&self, axis: SplitAxis) -> u16 {
        match self {
            Self::Pane(_) => 1,
            Self::Pair {
                axis: split_axis,
                first,
                second,
                ..
            } if *split_axis == axis => first
                .min_length(axis)
                .saturating_add(1)
                .saturating_add(second.min_length(axis)),
            Self::Pair { first, second, .. } => first.min_length(axis).max(second.min_length(axis)),
        }
    }

    pub(crate) fn swap(&mut self, a: T, b: T) {
        if a == b {
            return;
        }
        match self {
            Self::Pane(id) => {
                if *id == a {
                    *id = b;
                } else if *id == b {
                    *id = a;
                }
            }
            Self::Pair { first, second, .. } => {
                first.swap(a, b);
                second.swap(a, b);
            }
        }
    }

    pub(crate) fn contains(&self, target: T) -> bool {
        match self {
            Self::Pane(id) => *id == target,
            Self::Pair { first, second, .. } => first.contains(target) || second.contains(target),
        }
    }

    pub(crate) fn nudge_pane(&mut self, target: T, direction: Direction, step: u16) -> bool {
        let wanted_axis = match direction {
            Direction::Left | Direction::Right => SplitAxis::Columns,
            Direction::Up | Direction::Down => SplitAxis::Rows,
        };
        let grow_first = matches!(direction, Direction::Right | Direction::Down);
        self.nudge_inner(target, wanted_axis, grow_first, step.max(1))
    }

    fn nudge_inner(
        &mut self,
        target: T,
        wanted_axis: SplitAxis,
        grow_first: bool,
        step: u16,
    ) -> bool {
        let Self::Pair {
            axis,
            first,
            second,
            first_weight,
            second_weight,
        } = self
        else {
            return false;
        };
        let in_first = first.contains(target);
        let in_second = !in_first && second.contains(target);
        if !in_first && !in_second {
            return false;
        }
        let child_changed = if in_first {
            first.nudge_inner(target, wanted_axis, grow_first, step)
        } else {
            second.nudge_inner(target, wanted_axis, grow_first, step)
        };
        if child_changed {
            return true;
        }
        if *axis != wanted_axis {
            return false;
        }
        let total = u32::from(*first_weight) + u32::from(*second_weight);
        let (fw, sw) = if total < 20 {
            let scale = 20u32.div_ceil(total.max(1));
            (
                (u32::from(*first_weight) * scale) as u16,
                (u32::from(*second_weight) * scale) as u16,
            )
        } else {
            (*first_weight, *second_weight)
        };
        let total = fw.saturating_add(sw);
        if total < 4 {
            return false;
        }
        let min_w = (total / 10).max(2);
        let max_w = total.saturating_sub(min_w).max(min_w);
        let next_first = if grow_first {
            fw.saturating_add(step).min(max_w)
        } else {
            fw.saturating_sub(step).max(min_w)
        };
        let next_second = total.saturating_sub(next_first).max(1);
        if next_first == fw && next_second == sw {
            return false;
        }
        *first_weight = next_first;
        *second_weight = next_second;
        true
    }

    #[cfg(test)]
    pub(crate) fn resize_terminal(
        &mut self,
        area: Rect,
        left_border: bool,
        node: usize,
        column: u16,
        row: u16,
    ) -> bool {
        self.resize_in_content(terminal_content_area(area, left_border), node, column, row)
    }

    pub(crate) fn resize_in_content(
        &mut self,
        content: Rect,
        node: usize,
        column: u16,
        row: u16,
    ) -> bool {
        let mut next = 0;
        self.resize_at(content, node, column, row, &mut next)
    }

    fn resize_at(
        &mut self,
        area: Rect,
        node: usize,
        column: u16,
        row: u16,
        next: &mut usize,
    ) -> bool {
        match self {
            Self::Pane(_) => false,
            Self::Pair {
                axis,
                first,
                second,
                first_weight,
                second_weight,
            } => {
                let current = *next;
                *next += 1;
                if current == node {
                    let length = match axis {
                        SplitAxis::Columns => area.width,
                        SplitAxis::Rows => area.height,
                    };
                    if length < 3 {
                        return false;
                    }
                    let gap = u16::from(length >= 3);
                    let available = length - gap;
                    if available < 2 {
                        return false;
                    }
                    let offset = match axis {
                        SplitAxis::Columns => column.saturating_sub(area.x),
                        SplitAxis::Rows => row.saturating_sub(area.y),
                    };
                    let min_first = first.min_length(*axis);
                    let min_second = second.min_length(*axis);
                    let first_size =
                        if u32::from(min_first) + u32::from(min_second) <= u32::from(available) {
                            offset.clamp(min_first, available - min_second)
                        } else {
                            offset.clamp(1, available - 1)
                        };
                    *first_weight = first_size;
                    *second_weight = available - first_size;
                    return true;
                }
                let (first_area, _, second_area) =
                    split_areas(area, *axis, *first_weight, *second_weight);
                first.resize_at(first_area, node, column, row, next)
                    || second.resize_at(second_area, node, column, row, next)
            }
        }
    }

    fn place(&self, area: Rect, regions: &mut TerminalRegions<T>, next: &mut usize) {
        match self {
            Self::Pane(id) => regions.panes.push((*id, area)),
            Self::Pair {
                axis,
                first,
                second,
                first_weight,
                second_weight,
            } => {
                let node = *next;
                *next += 1;
                let (first_area, divider, second_area) =
                    split_areas(area, *axis, *first_weight, *second_weight);
                regions.dividers.push(TerminalDivider {
                    node,
                    axis: *axis,
                    area: divider,
                });
                first.place(first_area, regions, next);
                second.place(second_area, regions, next);
            }
        }
    }
}

pub(crate) struct TerminalDivider {
    pub node: usize,
    pub axis: SplitAxis,
    pub area: Rect,
}

pub(crate) struct TerminalRegions<T> {
    pub panes: Vec<(T, Rect)>,
    pub dividers: Vec<TerminalDivider>,
}

fn split_areas(
    area: Rect,
    axis: SplitAxis,
    first_weight: u16,
    second_weight: u16,
) -> (Rect, Rect, Rect) {
    let length = match axis {
        SplitAxis::Columns => area.width,
        SplitAxis::Rows => area.height,
    };
    let gap = u16::from(length >= 3);
    let available = length - gap;
    let total = u32::from(first_weight + second_weight);
    let first = u16::try_from((u32::from(available) * u32::from(first_weight)).div_ceil(total))
        .unwrap_or(available)
        .min(available);
    let first = if available >= 2 {
        first.clamp(1, available - 1)
    } else {
        first
    };
    let second = available - first;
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

#[cfg(test)]
pub(crate) fn terminal_content_area(area: Rect, left_border: bool) -> Rect {
    let title = area.height.min(1);
    let left = u16::from(left_border && area.width > 1);
    Rect::new(
        area.x + left,
        area.y + title,
        area.width.saturating_sub(left),
        area.height.saturating_sub(title),
    )
}

#[cfg(test)]
pub(crate) fn terminal_regions<T: Copy + Eq>(
    area: Rect,
    splits: &Splits<T>,
    active: T,
    zoomed: bool,
    left_border: bool,
) -> TerminalRegions<T> {
    terminal_regions_in_content(
        terminal_content_area(area, left_border),
        splits,
        active,
        zoomed,
    )
}

pub(crate) fn terminal_regions_in_content<T: Copy + Eq>(
    content: Rect,
    splits: &Splits<T>,
    active: T,
    zoomed: bool,
) -> TerminalRegions<T> {
    let mut regions = TerminalRegions {
        panes: Vec::with_capacity(splits.len()),
        dividers: Vec::with_capacity(splits.len().saturating_sub(1)),
    };
    if !zoomed {
        let mut next = 0;
        splits.place(content, &mut regions, &mut next);
    }
    if !regions.panes.iter().any(|(id, _)| *id == active) {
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

#[allow(dead_code)]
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
    fn dragging_a_grid_divider_reweights_the_split() {
        let ids = [1u8, 2];
        let mut grid = Splits::grid(&ids).unwrap();
        let area = Rect::new(0, 0, 61, 21);
        let divider = terminal_regions(area, &grid, 1, false, false)
            .dividers
            .into_iter()
            .next()
            .expect("two panes have one divider");
        assert_eq!(divider.axis, SplitAxis::Columns);
        assert!(grid.resize_terminal(area, false, divider.node, 45, 10));

        let regions = terminal_regions(area, &grid, 1, false, false);
        let first = regions
            .panes
            .iter()
            .find(|(id, _)| *id == 1)
            .map(|(_, rect)| rect)
            .unwrap();
        let second = regions
            .panes
            .iter()
            .find(|(id, _)| *id == 2)
            .map(|(_, rect)| rect)
            .unwrap();
        assert_eq!(first.width, 45);
        assert_eq!(second.width, 15);
    }

    #[test]
    fn dragging_a_divider_keeps_nested_panes_visible() {
        let mut splits = Splits::Pane(1u8);
        splits.split(1, 2, SplitAxis::Columns);
        splits.split(2, 3, SplitAxis::Columns);
        let area = Rect::new(0, 0, 20, 21);
        assert!(splits.resize_terminal(area, false, 0, 19, 10));

        let regions = terminal_regions(area, &splits, 3, false, false);
        assert_eq!(regions.dividers.len(), 2);
        assert_eq!(regions.panes.len(), 3);
        assert!(
            regions.panes.iter().all(|(_, rect)| !rect.is_empty()),
            "{:?}",
            regions.panes
        );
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

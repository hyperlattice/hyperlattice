use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const PROTOCOL_VERSION: u16 = 1;
pub const DEFAULT_ROWS: u16 = 24;
pub const DEFAULT_COLS: u16 = 80;
pub const DEFAULT_SCROLLBACK: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(std::sync::Arc<str>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WindowId(std::sync::Arc<str>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PaneId(std::sync::Arc<str>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId(String);

macro_rules! id_type {
    ($ty:ty, $prefix:literal) => {
        impl $ty {
            pub fn new() -> Self {
                Self(format!("{}:{}", $prefix, Uuid::new_v4()).into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn short(&self) -> &str {
                let start = self.0.len().saturating_sub(6);
                &self.0[start..]
            }

            pub fn suffix(&self) -> &str {
                self.0.split_once(':').map_or(&self.0, |(_, id)| id)
            }
        }

        impl Default for $ty {
            fn default() -> Self {
                Self::new()
            }
        }

        impl std::fmt::Display for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl std::str::FromStr for $ty {
            type Err = std::convert::Infallible;

            fn from_str(value: &str) -> Result<Self, Self::Err> {
                Ok(Self(value.into()))
            }
        }

        impl std::borrow::Borrow<str> for $ty {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
    };
}

id_type!(SessionId, "session");
id_type!(WindowId, "window");
id_type!(PaneId, "pane");
id_type!(NodeId, "node");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub id: NodeId,
    pub name: String,
    pub os: String,
    pub arch: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

impl NodeInfo {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: NodeId::new(),
            name: name.into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            tags: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitDirection {
    Right,
    Left,
    Above,
    Below,
}

impl SplitDirection {
    pub fn axis(self) -> SplitAxis {
        match self {
            Self::Right | Self::Left => SplitAxis::Horizontal,
            Self::Above | Self::Below => SplitAxis::Vertical,
        }
    }

    pub fn new_first(self) -> bool {
        matches!(self, Self::Left | Self::Above)
    }
}

impl std::str::FromStr for SplitDirection {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "right" => Ok(Self::Right),
            "left" => Ok(Self::Left),
            "above" => Ok(Self::Above),
            "below" => Ok(Self::Below),
            _ => Err("direction must be right, left, above, or below".into()),
        }
    }
}

impl clap::ValueEnum for SplitDirection {
    fn value_variants<'a>() -> &'a [Self] {
        &[Self::Right, Self::Left, Self::Above, Self::Below]
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(match self {
            Self::Right => clap::builder::PossibleValue::new("right"),
            Self::Left => clap::builder::PossibleValue::new("left"),
            Self::Above => clap::builder::PossibleValue::new("above"),
            Self::Below => clap::builder::PossibleValue::new("below"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowLayoutPreset {
    Columns,
    Rows,
    MainLeft,
    MainTop,
    Tiled,
}

impl clap::ValueEnum for WindowLayoutPreset {
    fn value_variants<'a>() -> &'a [Self] {
        &[
            Self::Columns,
            Self::Rows,
            Self::MainLeft,
            Self::MainTop,
            Self::Tiled,
        ]
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(match self {
            Self::Columns => clap::builder::PossibleValue::new("columns"),
            Self::Rows => clap::builder::PossibleValue::new("rows"),
            Self::MainLeft => clap::builder::PossibleValue::new("main-left"),
            Self::MainTop => clap::builder::PossibleValue::new("main-top"),
            Self::Tiled => clap::builder::PossibleValue::new("tiled"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SplitAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayoutPreset {
    EvenColumns,
    EvenRows,
}

impl LayoutPreset {
    pub fn axis(self) -> SplitAxis {
        match self {
            Self::EvenColumns => SplitAxis::Horizontal,
            Self::EvenRows => SplitAxis::Vertical,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Layout {
    Pane(PaneId),
    Split {
        axis: SplitAxis,
        ratio: u8,
        first: Box<Layout>,
        second: Box<Layout>,
    },
}

impl Layout {
    pub fn pane_ids(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect_panes(&mut out);
        out
    }

    fn collect_panes(&self, out: &mut Vec<PaneId>) {
        match self {
            Self::Pane(id) => out.push(id.clone()),
            Self::Split { first, second, .. } => {
                first.collect_panes(out);
                second.collect_panes(out);
            }
        }
    }

    pub fn contains(&self, id: &PaneId) -> bool {
        match self {
            Self::Pane(pane) => pane == id,
            Self::Split { first, second, .. } => first.contains(id) || second.contains(id),
        }
    }

    pub fn split(
        &mut self,
        anchor: &PaneId,
        new_pane: PaneId,
        direction: SplitDirection,
        ratio: u8,
    ) -> bool {
        match self {
            Self::Pane(id) if id == anchor => {
                let old = Self::Pane(anchor.clone());
                let new = Self::Pane(new_pane);
                let axis = direction.axis();
                let (first, second) = if direction.new_first() {
                    (new, old)
                } else {
                    (old, new)
                };
                let first_ratio = if direction.new_first() {
                    ratio
                } else {
                    100_u8.saturating_sub(ratio)
                };
                *self = Self::Split {
                    axis,
                    ratio: first_ratio.clamp(1, 99),
                    first: Box::new(first),
                    second: Box::new(second),
                };
                true
            }
            Self::Pane(_) => false,
            Self::Split { first, second, .. } => {
                first.split(anchor, new_pane.clone(), direction, ratio)
                    || second.split(anchor, new_pane, direction, ratio)
            }
        }
    }

    pub fn remove(&mut self, target: &PaneId) -> bool {
        if matches!(self, Self::Pane(id) if id == target) {
            return true;
        }
        let mut replacement = None;
        if let Self::Split { first, second, .. } = self {
            if matches!(first.as_ref(), Self::Pane(id) if id == target) {
                replacement = Some(second.as_ref().clone());
            } else if matches!(second.as_ref(), Self::Pane(id) if id == target) {
                replacement = Some(first.as_ref().clone());
            } else {
                return first.remove(target) || second.remove(target);
            }
        }
        if let Some(replacement) = replacement {
            *self = replacement;
        }
        false
    }

    pub fn first_pane(&self) -> Option<PaneId> {
        match self {
            Self::Pane(id) => Some(id.clone()),
            Self::Split { first, .. } => first.first_pane(),
        }
    }

    pub fn resize_ratio(&mut self, target: &PaneId, ratio: u8) -> bool {
        match self {
            Self::Pane(_) => false,
            Self::Split {
                axis: _,
                ratio: node_ratio,
                first,
                second,
            } => {
                let target_in_first = matches!(first.as_ref(), Self::Pane(id) if id == target);
                let target_in_second = matches!(second.as_ref(), Self::Pane(id) if id == target);
                if target_in_first || target_in_second {
                    let ratio = ratio.clamp(1, 99);
                    *node_ratio = if target_in_first {
                        ratio
                    } else {
                        100_u8.saturating_sub(ratio)
                    };
                    true
                } else {
                    first.resize_ratio(target, ratio) || second.resize_ratio(target, ratio)
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub cols: u16,
    pub rows: u16,
}

impl Rect {
    pub fn is_empty(self) -> bool {
        self.cols == 0 || self.rows == 0
    }
}

pub fn even_layout(panes: &[PaneId], preset: LayoutPreset) -> Option<Layout> {
    fn chain(panes: &[PaneId], axis: SplitAxis) -> Layout {
        if panes.len() == 1 {
            return Layout::Pane(panes[0].clone());
        }
        let ratio = (100 / panes.len()).clamp(1, 99) as u8;
        Layout::Split {
            axis,
            ratio,
            first: Box::new(Layout::Pane(panes[0].clone())),
            second: Box::new(chain(&panes[1..], axis)),
        }
    }
    (!panes.is_empty()).then(|| chain(panes, preset.axis()))
}

pub fn layout_rects(layout: &Layout, area: Rect) -> Vec<(PaneId, Rect)> {
    let mut out = Vec::new();
    visit_layout_rects(layout, area, |id, rect| out.push((id.clone(), rect)));
    out
}

pub(crate) fn visit_layout_rects<'a>(
    layout: &'a Layout,
    area: Rect,
    mut visit: impl FnMut(&'a PaneId, Rect),
) {
    fn walk<'a>(layout: &'a Layout, area: Rect, visit: &mut impl FnMut(&'a PaneId, Rect)) {
        if area.is_empty() {
            return;
        }
        match layout {
            Layout::Pane(id) => visit(id, area),
            Layout::Split {
                axis,
                ratio,
                first,
                second,
            } => match axis {
                SplitAxis::Horizontal => {
                    if area.cols < 3 {
                        first_rect_fallback(area, visit, first, second, true);
                        return;
                    }
                    let usable = area.cols.saturating_sub(1);
                    let first_cols = ((u32::from(usable) * u32::from(*ratio)) / 100) as u16;
                    let first_cols = first_cols.clamp(1, usable.saturating_sub(1).max(1));
                    let second_cols = usable.saturating_sub(first_cols);
                    walk(
                        first,
                        Rect {
                            x: area.x,
                            y: area.y,
                            cols: first_cols,
                            rows: area.rows,
                        },
                        visit,
                    );
                    walk(
                        second,
                        Rect {
                            x: area.x + first_cols + 1,
                            y: area.y,
                            cols: second_cols,
                            rows: area.rows,
                        },
                        visit,
                    );
                }
                SplitAxis::Vertical => {
                    if area.rows < 3 {
                        first_rect_fallback(area, visit, first, second, false);
                        return;
                    }
                    let usable = area.rows.saturating_sub(1);
                    let first_rows = ((u32::from(usable) * u32::from(*ratio)) / 100) as u16;
                    let first_rows = first_rows.clamp(1, usable.saturating_sub(1).max(1));
                    let second_rows = usable.saturating_sub(first_rows);
                    walk(
                        first,
                        Rect {
                            x: area.x,
                            y: area.y,
                            cols: area.cols,
                            rows: first_rows,
                        },
                        visit,
                    );
                    walk(
                        second,
                        Rect {
                            x: area.x,
                            y: area.y + first_rows + 1,
                            cols: area.cols,
                            rows: second_rows,
                        },
                        visit,
                    );
                }
            },
        }
    }

    fn first_rect_fallback<'a>(
        area: Rect,
        visit: &mut impl FnMut(&'a PaneId, Rect),
        first: &'a Layout,
        second: &'a Layout,
        horizontal: bool,
    ) {
        if horizontal {
            let first_cols = (area.cols / 2).max(1);
            walk(
                first,
                Rect {
                    cols: first_cols.min(area.cols),
                    ..area
                },
                visit,
            );
            if area.cols > first_cols {
                walk(
                    second,
                    Rect {
                        x: area.x + first_cols,
                        cols: area.cols - first_cols,
                        ..area
                    },
                    visit,
                );
            }
        } else {
            let first_rows = (area.rows / 2).max(1);
            walk(
                first,
                Rect {
                    rows: first_rows.min(area.rows),
                    ..area
                },
                visit,
            );
            if area.rows > first_rows {
                walk(
                    second,
                    Rect {
                        y: area.y + first_rows,
                        rows: area.rows - first_rows,
                        ..area
                    },
                    visit,
                );
            }
        }
    }

    walk(layout, area, &mut visit);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaneStatus {
    Running,
    Exited(i32),
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProgramState {
    Idle,
    Working,
    Done,
    Blocked,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProgramBlockedKind {
    Permission,
    Question,
    Auth,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramStatusRecord {
    pub id: String,
    pub state: ProgramState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProgramBlockedKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, rename = "msg", skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneActivity {
    #[default]
    Unknown,
    Running,
    Idle,
    Working,
    WaitingForApproval,
    WaitingForInput,
    Done,
    Error,
    Exited,
    Closed,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CommandSpec {
    pub argv: Vec<String>,
    pub shell: Option<String>,
    pub shell_none: bool,
    pub interactive: bool,
    pub env: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub command: CommandSpec,
    pub cwd: Option<String>,
    pub keep_open: bool,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub label: Option<String>,
    pub windows: usize,
    pub panes: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pane_ids: Vec<PaneId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: WindowId,
    pub label: Option<String>,
    pub active: bool,
    pub focused_pane: Option<PaneId>,
    pub panes: Vec<PaneId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneInfo {
    pub id: PaneId,
    pub session: SessionId,
    pub window: Option<WindowId>,
    pub label: Option<String>,
    pub status: PaneStatus,
    #[serde(default)]
    pub activity: PaneActivity,
    #[serde(default)]
    pub program_records: Vec<ProgramStatusRecord>,
    pub rows: u16,
    pub cols: u16,
    pub output_bytes: u64,
    pub pid: Option<u32>,
    pub cwd: Option<String>,
    pub command: Vec<String>,
    pub title: Option<String>,
    pub input_locked: bool,
    /// Number of live stream subscriptions on this pane.
    #[serde(default)]
    pub output_subscribers: u32,
    #[serde(default)]
    pub agent_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneActivityInfo {
    pub id: PaneId,
    pub session: SessionId,
    pub window: Option<WindowId>,
    pub status: PaneStatus,
    #[serde(default)]
    pub activity: PaneActivity,
    #[serde(default)]
    pub program_records: Vec<ProgramStatusRecord>,
    #[serde(default)]
    pub agent_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionInspection {
    pub session: SessionInfo,
    pub active_window: Option<WindowId>,
    pub windows: Vec<WindowInfo>,
    pub panes: Vec<PaneInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaptureFormat {
    Text,
    Vt,
    Html,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    #[serde(
        default,
        rename = "seq",
        skip_serializing_if = "event_sequence_is_zero"
    )]
    pub sequence: u64,
    pub at: chrono::DateTime<chrono::Utc>,
    pub kind: String,
    pub session: Option<SessionId>,
    pub window: Option<WindowId>,
    pub pane: Option<PaneId>,
    pub data: serde_json::Value,
}

fn event_sequence_is_zero(sequence: &u64) -> bool {
    *sequence == 0
}

impl Event {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            sequence: 0,
            at: chrono::Utc::now(),
            kind: kind.into(),
            session: None,
            window: None,
            pane: None,
            data: serde_json::Value::Null,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_remove_layout() {
        let a = PaneId::new();
        let b = PaneId::new();
        let c = PaneId::new();
        let mut layout = Layout::Pane(a.clone());
        assert!(layout.split(&a, b.clone(), SplitDirection::Right, 50));
        assert!(layout.split(&b, c.clone(), SplitDirection::Below, 40));
        assert_eq!(layout.pane_ids().len(), 3);
        assert!(!layout.remove(&b));
        assert_eq!(layout.pane_ids().len(), 2);
        assert!(layout.contains(&a));
        assert!(layout.contains(&c));
    }

    #[test]
    fn resize_ratio_changes_the_innermost_parent_split() {
        let a = PaneId::new();
        let b = PaneId::new();
        let c = PaneId::new();
        let mut layout = Layout::Pane(a.clone());
        assert!(layout.split(&a, b.clone(), SplitDirection::Right, 50));
        assert!(layout.split(&b, c.clone(), SplitDirection::Below, 40));
        assert!(layout.resize_ratio(&c, 80));

        let Layout::Split {
            ratio: outer_ratio,
            second,
            ..
        } = &layout
        else {
            panic!("outer split missing")
        };
        assert_eq!(*outer_ratio, 50);
        let Layout::Split {
            ratio: inner_ratio, ..
        } = second.as_ref()
        else {
            panic!("inner split missing")
        };
        assert_eq!(*inner_ratio, 20);
    }

    #[test]
    fn even_column_layout_balances_three_panes() {
        let panes = vec![PaneId::new(), PaneId::new(), PaneId::new()];
        let layout = even_layout(&panes, LayoutPreset::EvenColumns).unwrap();
        assert_eq!(layout.pane_ids(), panes);
        let rects = layout_rects(
            &layout,
            Rect {
                x: 0,
                y: 0,
                cols: 90,
                rows: 30,
            },
        );
        assert_eq!(rects.len(), 3);
        let widths: Vec<_> = rects.iter().map(|(_, rect)| rect.cols).collect();
        assert!(widths.iter().max().unwrap() - widths.iter().min().unwrap() <= 1);
        assert!(rects.iter().all(|(_, rect)| rect.rows == 30));
    }

    #[test]
    fn even_row_layout_balances_three_panes() {
        let panes = vec![PaneId::new(), PaneId::new(), PaneId::new()];
        let layout = even_layout(&panes, LayoutPreset::EvenRows).unwrap();
        assert_eq!(layout.pane_ids(), panes);
        let rects = layout_rects(
            &layout,
            Rect {
                x: 0,
                y: 0,
                cols: 90,
                rows: 30,
            },
        );
        assert_eq!(rects.len(), 3);
        let heights: Vec<_> = rects.iter().map(|(_, rect)| rect.rows).collect();
        assert!(heights.iter().max().unwrap() - heights.iter().min().unwrap() <= 1);
        assert!(rects.iter().all(|(_, rect)| rect.cols == 90));
    }

    #[test]
    fn horizontal_rects_use_divider() {
        let a = PaneId::new();
        let b = PaneId::new();
        let mut layout = Layout::Pane(a.clone());
        layout.split(&a, b.clone(), SplitDirection::Right, 50);
        let rects = layout_rects(
            &layout,
            Rect {
                x: 0,
                y: 0,
                cols: 81,
                rows: 24,
            },
        );
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0].1.cols + rects[1].1.cols, 80);
        assert_eq!(rects[1].1.x, rects[0].1.cols + 1);
    }
    #[test]
    fn pane_info_deserializes_without_activity_for_older_servers() {
        let pane = PaneInfo {
            id: PaneId::new(),
            session: SessionId::new(),
            window: None,
            label: None,
            status: PaneStatus::Running,
            activity: PaneActivity::Working,
            program_records: Vec::new(),
            rows: 24,
            cols: 80,
            output_bytes: 0,
            pid: None,
            cwd: None,
            command: Vec::new(),
            title: None,
            input_locked: false,
            output_subscribers: 0,
            agent_name: None,
        };
        let mut value = serde_json::to_value(&pane).unwrap();
        value.as_object_mut().unwrap().remove("activity");
        let decoded: PaneInfo = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.activity, PaneActivity::Unknown);
    }
}

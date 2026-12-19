pub mod agent;
pub mod modes;
pub mod overlays;
pub mod rail;
pub mod selection;

use crate::app::{Action, ActionSender, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::layout::{
    Direction, Layout, MIN_RIGHT_TERMINAL_WIDTH, MIN_SIDE_CHAT_WIDTH, SplitAxis, Splits,
    TerminalDock, terminal_neighbor, terminal_regions_in_content,
};
use crate::picker::{Kind, Purpose, Spec};
use crate::prefs::Prefs;
use crate::{theme::Role, ui};
use hl_core::{Notice, NoticeLevel, SessionId};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Instant;

const MIN_PANE_WIDTH: u16 = 17;
const MIN_PANE_HEIGHT: u16 = 5;
const SCROLLBACK: usize = 2000;
const SCROLLBACK_BUDGET: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PaneId(u64);

impl PaneId {
    pub(crate) fn number(self) -> u64 {
        self.0
    }

    pub(crate) fn from_number(number: u64) -> Self {
        Self(number)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellTask {
    pub id: u64,
    pub label: String,
    pub manual_label: bool,
    pub ended: bool,
    pub cwd: Option<std::path::PathBuf>,
    pub host: Option<String>,
    pub mux_session: Option<String>,
    pub mux_pane: Option<String>,
    pub tab: usize,
    pub active_in_tab: bool,
    pub active_tab: bool,
    pub tab_zoomed: bool,
    pub scrollback_offset: usize,
    pub scrollback_rows: usize,
    pub scrollback_generation: u64,
    pub scrollback_anchor: Vec<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredShell {
    pub cwd: Option<PathBuf>,
    pub host: Option<String>,
    pub label: Option<String>,
    pub manual_label: bool,
    pub mux_session: Option<String>,
    pub mux_pane: Option<String>,
    pub tab: Option<usize>,
    pub new_tab: bool,
    pub active_in_tab: bool,
    pub active_tab: bool,
    pub tab_zoomed: bool,
    pub scrollback_offset: usize,
    pub scrollback_rows: usize,
    pub scrollback_generation: u64,
    pub scrollback_anchor: Vec<u64>,
    pub defer_layout: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoredSplitAxis {
    Columns,
    Rows,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoredSplit {
    // Leaf indexes use the order restore recreates shells in: restorable shell
    // order with each tab's active shell moved last.
    Leaf(usize),
    Pair {
        axis: RestoredSplitAxis,
        first: Box<RestoredSplit>,
        second: Box<RestoredSplit>,
        first_weight: u16,
        second_weight: u16,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoredTabSplit {
    pub tab: usize,
    pub split: RestoredSplit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneKind {
    Shell,
    Chat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneConnection {
    Local,
    Connecting,
    Live,
    Reconnecting,
    Syncing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneView {
    pub id: PaneId,
    pub kind: PaneKind,
    pub session: Option<SessionId>,
    pub area: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Spawn {
        pane: PaneId,
        cwd: Option<PathBuf>,
        host: Option<String>,
        requirements: Vec<String>,
        mux_session: Option<String>,
        mux_pane: Option<String>,
        rows: u16,
        cols: u16,
        scrollback: usize,
    },
    Resize {
        pane: PaneId,
        rows: u16,
        cols: u16,
    },
    Write {
        pane: PaneId,
        bytes: Vec<u8>,
    },
    Acknowledge {
        pane: PaneId,
        bytes: bytes::Bytes,
    },
    Close(PaneId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSessionChoice {
    pub host: String,
    pub session: String,
    pub pane: Option<String>,
    pub label: Option<String>,
    pub panes: usize,
    pub age_seconds: Option<u64>,
    pub online: bool,
}

pub struct State {
    open: bool,
    side_chat_width: Option<u16>,
    dragging: bool,
    split_drag: Option<usize>,
    broadcast: bool,
    window_focused: bool,
    surface_focused: bool,
    remote_sessions: Vec<RemoteSessionChoice>,
    remote_machines: Vec<overlays::RemoteMachineInfo>,
    collapsed_machines: HashSet<String>,
    rail_open: bool,
    tab_bar_bottom: bool,
    distinct_symbols: bool,
    mode: modes::TerminalMode,
    mouse_selection: Option<selection::MouseSelection>,
    last_click: Option<selection::LastClick>,
    last_tab_click: Option<(usize, Instant)>,
    hovered_link: Option<selection::HoveredLink>,
    context_menu: Option<overlays::ContextMenu>,
    goto: Option<overlays::GotoPicker>,
    machines_modal: Option<overlays::MachinesModal>,
    popup: Option<Pane>,
    last_rail_hits: RefCell<Vec<rail::RailRowHit>>,
    last_nav_actions: RefCell<Vec<rail::RailHit>>,
    last_tab_hits: RefCell<Vec<(Rect, TabBarHit)>>,
    tabs: Vec<Tab>,
    tab: usize,
    next_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabBarHit {
    ToggleRail,
    SelectTab(usize),
    NewTab,
    ToggleZoom,
    ToggleSync,
    OpenMachines,
    ClosePanel,
}

struct Tab {
    name: Option<String>,
    panes: Vec<Pane>,
    active: usize,
    splits: Splits<PaneId>,
    zoomed: bool,
    orchestrator: Option<PaneId>,
}

struct ScrollbackViewportRestore {
    offset: usize,
    scrollback_rows: Option<usize>,
    scrollback_generation: Option<u64>,
    anchor: Vec<u64>,
}

struct Pane {
    id: PaneId,
    kind: PaneKind,
    session: Option<SessionId>,
    label: Option<String>,
    manual_label: bool,
    cwd: Option<PathBuf>,
    host: Option<String>,
    requirements: Vec<String>,
    mux_session: Option<String>,
    mux_pane: Option<String>,
    restore_scrollback_offset: Option<ScrollbackViewportRestore>,
    scrollback_replay_complete: bool,
    connection: PaneConnection,
    latency_ms: Option<u32>,
    scrollback: usize,
    parser: Option<vt100::Parser<Replies>>,
    // Temporarily suppresses spawning/resizing while a persisted split tree is
    // waiting to replace the provisional grid layout.
    defer_layout: bool,
    ended: bool,
    pending_input: Vec<String>,
    search_query: Option<String>,
    search_match: Option<usize>,
    agent: Option<agent::PaneAgent>,
    last_agent_scan: Option<Instant>,
}

#[derive(Default)]
struct Replies {
    bytes: Vec<u8>,
    title: Option<Vec<u8>>,
    osc7501: Vec<agent::Osc7501Update>,
    scrollback_generation_tracked: bool,
}

impl vt100::Callbacks for Replies {
    fn set_window_title(&mut self, _: &mut vt100::Screen, title: &[u8]) {
        self.title = Some(title.to_vec());
    }

    fn unhandled_osc(&mut self, _: &mut vt100::Screen, params: &[&[u8]]) {
        if let Some(update) = agent::parse_osc_7501(params) {
            self.osc7501.push(update);
        }
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        final_char: char,
    ) {
        if first.is_none() && second.is_none() && final_char == 'n' {
            match params {
                [[5]] => self.bytes.extend_from_slice(b"\x1b[0n"),
                [[6]] => {
                    let (row, column) = screen.cursor_position();
                    self.bytes
                        .extend_from_slice(format!("\x1b[{};{}R", row + 1, column + 1).as_bytes());
                }
                _ => {}
            }
        }
    }
}

impl State {
    pub fn new(_actions: ActionSender) -> Self {
        Self {
            open: false,
            side_chat_width: None,
            dragging: false,
            split_drag: None,
            broadcast: false,
            window_focused: true,
            surface_focused: false,
            remote_sessions: Vec::new(),
            remote_machines: Vec::new(),
            collapsed_machines: HashSet::new(),
            rail_open: true,
            tab_bar_bottom: false,
            distinct_symbols: false,
            mode: modes::TerminalMode::Normal,
            mouse_selection: None,
            last_click: None,
            last_tab_click: None,
            hovered_link: None,
            context_menu: None,
            goto: None,
            machines_modal: None,
            popup: None,
            last_rail_hits: RefCell::new(Vec::new()),
            last_nav_actions: RefCell::new(Vec::new()),
            last_tab_hits: RefCell::new(Vec::new()),
            tabs: Vec::new(),
            tab: 0,
            next_id: 1,
        }
    }

    fn pane(&mut self, cx: &UpdateCx, kind: PaneKind) -> Pane {
        let id = PaneId(self.next_id);
        self.next_id += 1;
        Pane {
            id,
            kind,
            session: None,
            label: None,
            manual_label: false,
            cwd: cx.model.active_session().map(|session| session.cwd.clone()),
            host: None,
            requirements: Vec::new(),
            mux_session: None,
            mux_pane: None,
            restore_scrollback_offset: None,
            scrollback_replay_complete: false,
            connection: PaneConnection::Local,
            latency_ms: None,
            scrollback: SCROLLBACK,
            parser: None,
            defer_layout: false,
            ended: false,
            pending_input: Vec::new(),
            search_query: None,
            search_match: None,
            agent: None,
            last_agent_scan: None,
        }
    }

    fn add_tab(&mut self, cx: &UpdateCx, kind: PaneKind) {
        let pane = self.pane(cx, kind);
        self.tab = self.tabs.len();
        self.tabs.push(Tab {
            name: None,
            splits: Splits::Pane(pane.id),
            panes: vec![pane],
            active: 0,
            zoomed: false,
            orchestrator: None,
        });
    }

    fn active(&mut self) -> Option<&mut Pane> {
        let tab = self.tabs.get_mut(self.tab)?;
        tab.panes.get_mut(tab.active)
    }

    fn by_id(&mut self, id: PaneId) -> Option<&mut Pane> {
        if let Some(popup) = self.popup.as_mut()
            && popup.id == id
        {
            return Some(popup);
        }
        self.tabs
            .iter_mut()
            .flat_map(|tab| &mut tab.panes)
            .find(|pane| pane.id == id)
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Focus(bool),
    SurfaceFocus(bool),
    Paste(String),
    Layout(Option<Rect>),
    Run {
        cwd: Option<PathBuf>,
        command: String,
    },
    RestoreShell(RestoredShell),
    RestoreTabSplits(Vec<RestoredTabSplit>),
    Output {
        pane: PaneId,
        bytes: bytes::Bytes,
        len: usize,
    },
    Resync {
        pane: PaneId,
        bytes: Vec<u8>,
        scrollback_complete: bool,
    },
    ResyncStart {
        pane: PaneId,
        scrollback_complete: bool,
    },
    ScrollbackGeneration {
        pane: PaneId,
        generation: u64,
    },
    Connection {
        pane: PaneId,
        connection: PaneConnection,
    },
    Latency {
        pane: PaneId,
        latency_ms: u32,
    },
    Label {
        pane: PaneId,
        label: String,
    },
    Host {
        pane: PaneId,
        host: String,
    },
    HostResolved {
        pane: PaneId,
        host: Option<String>,
    },
    MuxIdentity {
        pane: PaneId,
        session: String,
        mux_pane: String,
    },
    RemoteSessions(Vec<RemoteSessionChoice>),
    RemoteMachines(Vec<overlays::RemoteMachineInfo>),
    Exited(PaneId, Option<u32>),
    Drained(PaneId),
    Bind {
        pane: PaneId,
        session: Option<SessionId>,
    },
    Activate(PaneId),
    Picked {
        tag: String,
        value: String,
    },
}

pub fn commands() -> Vec<CommandSpec> {
    [
        (
            "terminal.toggle",
            "Split screen: open or close a chat on the right",
        ),
        (
            "terminal.grid",
            "Split screen: show a grid of chats on the right",
        ),
        (
            "terminal.broadcast",
            "Terminal: broadcast command or toggle sync input to all panes",
        ),
        (
            "terminal.spawn",
            "Terminal: spawn a pane running any shell or agent command",
        ),
        (
            "terminal.attach",
            "Terminal: attach a pane to an existing remote mux session",
        ),
        (
            "terminal.orchestrate",
            "Terminal: choose the pane that controls worker panes",
        ),
        ("terminal.focusPane", "Terminal: focus pane by number (1-9)"),
        ("terminal.renamePane", "Terminal: label the active pane"),
        ("terminal.new", "Terminal: new terminal tab"),
        ("terminal.newShell", "Terminal: new shell tab"),
        ("terminal.split", "Terminal: split the selected tab"),
        ("terminal.splitShell", "Terminal: split with a shell"),
        (
            "terminal.splitShellDown",
            "Terminal: split below with a shell",
        ),
        ("terminal.splitDown", "Terminal: split below"),
        ("terminal.zoom", "Terminal: toggle split zoom"),
        (
            "terminal.focusLeft",
            "Terminal: focus the split to the left",
        ),
        (
            "terminal.focusRight",
            "Terminal: focus the split to the right",
        ),
        ("terminal.focusUp", "Terminal: focus the split above"),
        ("terminal.focusDown", "Terminal: focus the split below"),
        ("terminal.selectTab", "Terminal: select a tab by number"),
        ("terminal.selectPane", "Terminal: select a pane by number"),
        ("terminal.close", "Terminal: close the focused terminal"),
        ("terminal.copy", "Terminal: copy visible terminal text"),
        (
            "terminal.copyAll",
            "Terminal: copy scrollback and visible terminal text",
        ),
        ("terminal.clear", "Terminal: clear the focused terminal"),
        ("terminal.search", "Terminal: search scrollback"),
        (
            "terminal.searchAgain",
            "Terminal: repeat the last scrollback search",
        ),
        ("terminal.scrollPageUp", "Terminal: scroll one page up"),
        ("terminal.scrollPageDown", "Terminal: scroll one page down"),
        (
            "terminal.scrollStart",
            "Terminal: jump to the oldest scrollback",
        ),
        (
            "terminal.scrollLatest",
            "Terminal: jump to the latest output",
        ),
        ("terminal.stopTask", "Terminal: stop a background terminal"),
        (
            "terminal.stopAll",
            "Terminal: stop all background terminals",
        ),
        ("terminal.nextTab", "Terminal: next terminal tab"),
        ("terminal.prevTab", "Terminal: previous terminal tab"),
        ("terminal.nextPane", "Terminal: focus the next split"),
        ("terminal.prefix", "Terminal: enter prefix mode (Ctrl+B)"),
        (
            "terminal.goto",
            "Terminal: Go To agent or pane across machines",
        ),
        (
            "terminal.machines",
            "Terminal: manage remote SSH/Tailscale machines",
        ),
        (
            "terminal.popup",
            "Terminal: toggle floating popup scratch terminal",
        ),
        ("terminal.copyMode", "Terminal: enter vim copy mode"),
        (
            "terminal.resizeMode",
            "Terminal: enter keyboard resize mode",
        ),
        (
            "terminal.toggleRail",
            "Terminal: toggle agents & machines rail",
        ),
        (
            "terminal.toggleTabBar",
            "Terminal: move tab bar between top and bottom",
        ),
        (
            "terminal.toggleSymbols",
            "Terminal: toggle distinct agent status symbols",
        ),
        ("terminal.renameTab", "Terminal: rename the active tab"),
        (
            "terminal.swapLeft",
            "Terminal: swap pane with left neighbor",
        ),
        (
            "terminal.swapRight",
            "Terminal: swap pane with right neighbor",
        ),
        ("terminal.swapUp", "Terminal: swap pane with upper neighbor"),
        (
            "terminal.swapDown",
            "Terminal: swap pane with lower neighbor",
        ),
    ]
    .into_iter()
    .map(|(id, title)| {
        let spec = CommandSpec::new(id, title);
        if matches!(
            id,
            "terminal.selectTab" | "terminal.selectPane" | "terminal.stopTask" | "terminal.prefix"
        ) {
            spec.hidden()
        } else if id == "terminal.focusPane" {
            spec.requires_argument()
        } else {
            spec
        }
    })
    .collect()
}

pub fn captures_input(state: &State) -> bool {
    state.context_menu.is_some()
        || state.goto.is_some()
        || state.machines_modal.is_some()
        || state.popup.is_some()
        || state.mode.is_modal()
}

pub fn is_open(state: &State) -> bool {
    state.open
}

pub fn side_chat_width(state: &State) -> Option<u16> {
    state.side_chat_width
}

pub fn is_dragging(state: &State) -> bool {
    state.dragging
        || state.split_drag.is_some()
        || state.mouse_selection.is_some_and(|sel| sel.active)
}

pub fn tab_count(state: &State) -> usize {
    state.tabs.len()
}

pub fn shell_tasks(state: &State) -> Vec<ShellTask> {
    state
        .tabs
        .iter()
        .enumerate()
        .flat_map(|(tab_index, tab)| {
            tab.panes
                .iter()
                .enumerate()
                .map(move |(pane_index, pane)| (tab_index, tab, pane_index, pane))
        })
        .filter(|(_, _, _, pane)| pane.kind == PaneKind::Shell)
        .map(|(tab_index, tab, pane_index, pane)| ShellTask {
            id: pane.id.number(),
            label: pane
                .label
                .clone()
                .unwrap_or_else(|| format!("Shell {}", pane.id.number())),
            ended: pane.ended,
            cwd: pane.cwd.clone(),
            host: pane.host.clone(),
            manual_label: pane.manual_label,
            mux_session: pane.mux_session.clone(),
            mux_pane: pane.mux_pane.clone(),
            tab: tab_index,
            active_in_tab: pane_index == tab.active,
            active_tab: tab_index == state.tab,
            tab_zoomed: tab.zoomed,
            scrollback_offset: pane
                .parser
                .as_ref()
                .map(|parser| parser.screen().scrollback())
                .unwrap_or(0),
            scrollback_rows: pane
                .parser
                .as_ref()
                .map(|parser| parser.screen().scrollback_rows())
                .unwrap_or(0),
            scrollback_generation: pane
                .parser
                .as_ref()
                .map(|parser| parser.screen().scrollback_generation())
                .unwrap_or(0),
            scrollback_anchor: pane
                .parser
                .as_ref()
                .filter(|parser| parser.screen().scrollback() > 0)
                .map(|parser| viewport_anchor(parser.screen()))
                .unwrap_or_default(),
        })
        .collect()
}

fn restore_ordered_pane_indices(tab: &Tab) -> std::collections::HashMap<PaneId, usize> {
    let restorable = |pane: &Pane| pane.kind == PaneKind::Shell && !pane.ended;
    let mut order: Vec<PaneId> = tab
        .panes
        .iter()
        .enumerate()
        .filter(|(index, pane)| *index != tab.active && restorable(pane))
        .map(|(_, pane)| pane.id)
        .collect();
    if let Some(active) = tab.panes.get(tab.active).filter(|pane| restorable(pane)) {
        order.push(active.id);
    }
    order
        .into_iter()
        .enumerate()
        .map(|(index, id)| (id, index))
        .collect()
}

fn encode_existing_split(
    splits: &Splits<PaneId>,
    indices: &std::collections::HashMap<PaneId, usize>,
) -> Option<RestoredSplit> {
    match splits {
        Splits::Pane(id) => indices.get(id).copied().map(RestoredSplit::Leaf),
        Splits::Pair {
            axis,
            first,
            second,
            first_weight,
            second_weight,
        } => {
            let encoded_first = encode_existing_split(first, indices);
            let encoded_second = encode_existing_split(second, indices);
            match (encoded_first, encoded_second) {
                (Some(first), Some(second)) => Some(RestoredSplit::Pair {
                    axis: match axis {
                        SplitAxis::Columns => RestoredSplitAxis::Columns,
                        SplitAxis::Rows => RestoredSplitAxis::Rows,
                    },
                    first: Box::new(first),
                    second: Box::new(second),
                    first_weight: *first_weight,
                    second_weight: *second_weight,
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            }
        }
    }
}

pub fn layout_restore_pending(state: &State) -> bool {
    state
        .tabs
        .iter()
        .flat_map(|tab| &tab.panes)
        .any(|pane| pane.defer_layout)
}

pub fn shell_split_layouts(state: &State) -> Vec<(usize, RestoredSplit)> {
    state
        .tabs
        .iter()
        .enumerate()
        .filter(|(_, tab)| {
            tab.panes
                .iter()
                .filter(|pane| pane.kind == PaneKind::Shell && !pane.ended)
                .count()
                > 1
        })
        .filter_map(|(index, tab)| {
            let indices = restore_ordered_pane_indices(tab);
            encode_existing_split(&tab.splits, &indices).map(|split| (index, split))
        })
        .collect()
}

fn validate_restored_split(split: &RestoredSplit, pane_count: usize, seen: &mut [bool]) -> bool {
    match split {
        RestoredSplit::Leaf(index) => {
            if *index >= pane_count || seen[*index] {
                return false;
            }
            seen[*index] = true;
            true
        }
        RestoredSplit::Pair {
            first,
            second,
            first_weight,
            second_weight,
            ..
        } => {
            *first_weight > 0
                && *second_weight > 0
                && validate_restored_split(first, pane_count, seen)
                && validate_restored_split(second, pane_count, seen)
        }
    }
}

fn restored_split_leaf_count(split: &RestoredSplit) -> usize {
    match split {
        RestoredSplit::Leaf(_) => 1,
        RestoredSplit::Pair { first, second, .. } => {
            restored_split_leaf_count(first) + restored_split_leaf_count(second)
        }
    }
}

fn decode_restored_split(split: &RestoredSplit, panes: &[Pane]) -> Option<Splits<PaneId>> {
    match split {
        RestoredSplit::Leaf(index) => panes.get(*index).map(|pane| Splits::Pane(pane.id)),
        RestoredSplit::Pair {
            axis,
            first,
            second,
            first_weight,
            second_weight,
        } => Some(Splits::Pair {
            axis: match axis {
                RestoredSplitAxis::Columns => SplitAxis::Columns,
                RestoredSplitAxis::Rows => SplitAxis::Rows,
            },
            first: Box::new(decode_restored_split(first, panes)?),
            second: Box::new(decode_restored_split(second, panes)?),
            first_weight: *first_weight,
            second_weight: *second_weight,
        }),
    }
}

pub fn active_pane(state: &State) -> Option<(PaneId, PaneKind)> {
    let tab = state.tabs.get(state.tab).filter(|_| state.open)?;
    let pane = tab.panes.get(tab.active)?;
    Some((pane.id, pane.kind))
}

pub fn replace_session(state: &mut State, old: SessionId, new: SessionId) {
    for tab in &mut state.tabs {
        for pane in &mut tab.panes {
            if pane.session == Some(old) {
                pane.session = Some(new);
            }
        }
    }
}

pub fn orchestrated_sessions(state: &State, orchestrator_session: SessionId) -> Vec<SessionId> {
    let mut workers = Vec::new();
    for tab in &state.tabs {
        let orchestrates = tab.orchestrator.is_some_and(|id| {
            tab.panes.iter().any(|pane| {
                pane.id == id
                    && pane.kind == PaneKind::Chat
                    && pane.session == Some(orchestrator_session)
            })
        });
        if !orchestrates {
            continue;
        }
        for session in tab
            .panes
            .iter()
            .filter(|pane| pane.kind == PaneKind::Chat)
            .filter_map(|pane| pane.session)
        {
            if session != orchestrator_session && !workers.contains(&session) {
                workers.push(session);
            }
        }
    }
    workers
}

#[derive(Clone, Copy, Debug)]
struct SurfaceLayout {
    bar: Rect,
    rail: Option<Rect>,
    content: Rect,
    left_border: bool,
}

fn surface_layout(
    state: &State,
    area: Rect,
    dock: TerminalDock,
    chat_shown: bool,
) -> SurfaceLayout {
    let left_border = has_left_border(dock, chat_shown);
    let left = u16::from(left_border && area.width > 1);
    let inner = Rect::new(
        area.x + left,
        area.y,
        area.width.saturating_sub(left),
        area.height,
    );
    let bar_h = inner.height.min(1);
    let (bar, body) = if state.tab_bar_bottom && inner.height > 1 {
        (
            Rect::new(inner.x, inner.bottom() - bar_h, inner.width, bar_h),
            Rect::new(inner.x, inner.y, inner.width, inner.height - bar_h),
        )
    } else {
        (
            Rect::new(inner.x, inner.y, inner.width, bar_h),
            Rect::new(inner.x, inner.y + bar_h, inner.width, inner.height - bar_h),
        )
    };
    let show_rail = state.rail_open
        && body.width >= rail::RAIL_MIN_TERMINAL_WIDTH
        && (!chat_shown || body.width >= 96);
    if show_rail {
        let rail_rect = Rect::new(body.x, body.y, rail::RAIL_WIDTH, body.height);
        let content = Rect::new(
            body.x + rail::RAIL_WIDTH,
            body.y,
            body.width.saturating_sub(rail::RAIL_WIDTH),
            body.height,
        );
        SurfaceLayout {
            bar,
            rail: Some(rail_rect),
            content,
            left_border,
        }
    } else {
        SurfaceLayout {
            bar,
            rail: None,
            content: body,
            left_border,
        }
    }
}

pub fn panes(state: &State, layout: &Layout) -> Vec<PaneView> {
    let (Some(tab), Some(area)) = (state.tabs.get(state.tab), layout.terminal) else {
        return Vec::new();
    };
    if !state.open || area.is_empty() {
        return Vec::new();
    }
    let count = tab.panes.len();
    let surface = surface_layout(state, area, layout.terminal_dock, layout.chat_shown);
    terminal_regions_in_content(
        surface.content,
        &tab.splits,
        tab.panes[tab.active].id,
        tab.zoomed,
    )
    .panes
    .into_iter()
    .filter_map(|(id, rect)| {
        let pane = tab.panes.iter().find(|pane| pane.id == id)?;
        Some(PaneView {
            id,
            kind: pane.kind,
            session: pane.session,
            area: pane_content(pane.kind, count, tab.zoomed, rect),
        })
    })
    .filter(|view| !view.area.is_empty())
    .collect()
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.side_chat_width = prefs.side_chat_width;
    state.rail_open = prefs.terminal_rail_open;
    state.tab_bar_bottom = prefs.terminal_tab_bar_bottom;
    state.distinct_symbols = prefs.terminal_distinct_symbols;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.side_chat_width = state.side_chat_width;
    prefs.terminal_rail_open = state.rail_open;
    prefs.terminal_tab_bar_bottom = state.tab_bar_bottom;
    prefs.terminal_distinct_symbols = state.distinct_symbols;
}

pub fn preferred_height(_state: &State) -> u16 {
    12
}

fn effect(op: Operation) -> Action {
    Action::Effect(Effect::Terminal(op))
}

fn pane_has_header(kind: PaneKind, pane_count: usize, zoomed: bool, rect: Rect) -> bool {
    rect.height >= 3 && (kind == PaneKind::Chat || (pane_count > 1 && !zoomed))
}

fn pane_content(kind: PaneKind, pane_count: usize, zoomed: bool, rect: Rect) -> Rect {
    if pane_has_header(kind, pane_count, zoomed, rect) {
        Rect::new(rect.x, rect.y + 1, rect.width, rect.height - 1)
    } else {
        rect
    }
}

fn has_left_border(dock: TerminalDock, chat_shown: bool) -> bool {
    dock == TerminalDock::Right && chat_shown
}

fn estimated_terminal_area(state: &State, cx: &UpdateCx) -> Rect {
    if state.open
        && let Some(area) = cx.layout.terminal
    {
        return area;
    }
    let workspace_x = cx.layout.header.x;
    let workspace_width = cx.layout.header.width;
    let body_y = cx.layout.header.bottom();
    let body_height = cx
        .layout
        .area
        .height
        .saturating_sub(cx.layout.header.height);
    if cx.layout.chat_shown && workspace_width >= MIN_SIDE_CHAT_WIDTH + MIN_RIGHT_TERMINAL_WIDTH {
        let chat_width = state.side_chat_width.unwrap_or(workspace_width / 2).clamp(
            MIN_SIDE_CHAT_WIDTH,
            workspace_width - MIN_RIGHT_TERMINAL_WIDTH,
        );
        Rect::new(
            workspace_x + chat_width,
            body_y,
            workspace_width - chat_width,
            body_height,
        )
    } else {
        let terminal_height = 12.min(body_height / 2);
        Rect::new(
            workspace_x,
            body_y + body_height - terminal_height,
            workspace_width,
            terminal_height,
        )
    }
}

fn scrollback_for_panes(pane_count: usize) -> usize {
    (SCROLLBACK_BUDGET / pane_count.max(1)).clamp(16, SCROLLBACK)
}

fn grid_dimensions(area: Rect) -> (usize, usize) {
    let width = area.width.saturating_sub(1);
    let height = area.height.saturating_sub(1);
    let columns = (usize::from(width) + 1) / (usize::from(MIN_PANE_WIDTH) + 1);
    let rows = (usize::from(height) + 1) / (usize::from(MIN_PANE_HEIGHT) + 1);
    (columns.max(1), rows.max(1))
}

fn pane_capacity(area: Rect) -> usize {
    let (columns, rows) = grid_dimensions(area);
    columns * rows
}

fn fitted_grid_columns(count: usize, area: Rect) -> usize {
    let (max_columns, max_rows) = grid_dimensions(area);
    let root = count.isqrt();
    let balanced = if root * root == count { root } else { root + 1 };
    let mut columns = balanced.clamp(1, max_columns);
    while count.div_ceil(columns) > max_rows && columns < max_columns {
        columns += 1;
    }
    columns
}

fn split_capacity(state: &State, cx: &UpdateCx) -> usize {
    pane_capacity(estimated_terminal_area(state, cx))
}

fn reconcile_splits(tab: &mut Tab) {
    fn ordered(splits: &Splits<PaneId>, panes: &[Pane], index: &mut usize) -> bool {
        match splits {
            Splits::Pane(id) => {
                let matches = panes.get(*index).is_some_and(|pane| pane.id == *id);
                *index += 1;
                matches
            }
            Splits::Pair { first, second, .. } => {
                ordered(first, panes, index) && ordered(second, panes, index)
            }
        }
    }
    let mut index = 0;
    if ordered(&tab.splits, &tab.panes, &mut index) && index == tab.panes.len() {
        return;
    }
    let expected: Vec<PaneId> = tab.panes.iter().map(|pane| pane.id).collect();
    let mut layout_ids = Vec::new();
    tab.splits.ids(&mut layout_ids);
    let unique_layout: std::collections::HashSet<_> = layout_ids.iter().copied().collect();
    let valid = layout_ids.len() == unique_layout.len()
        && unique_layout.len() == tab.panes.len()
        && tab
            .panes
            .iter()
            .all(|pane| unique_layout.contains(&pane.id));
    if valid {
        return;
    }
    if let Some(splits) = Splits::grid(&expected) {
        tab.splits = splits;
    }
}

fn sync_layout(
    state: &mut State,
    area: Option<Rect>,
    dock: TerminalDock,
    chat_shown: bool,
) -> Vec<Action> {
    let Some(area) = area else {
        return Vec::new();
    };
    let surface = surface_layout(state, area, dock, chat_shown);
    let Some(tab) = state.tabs.get_mut(state.tab) else {
        return Vec::new();
    };
    if tab.panes.iter().any(|pane| pane.defer_layout) {
        return Vec::new();
    }
    reconcile_splits(tab);
    let pane_count = tab.panes.len();
    let zoomed = tab.zoomed;
    let regions = terminal_regions_in_content(
        surface.content,
        &tab.splits,
        tab.panes[tab.active].id,
        zoomed,
    );
    let ordered = regions.panes.len() == tab.panes.len()
        && regions
            .panes
            .iter()
            .zip(&tab.panes)
            .all(|((id, _), pane)| *id == pane.id);
    let positions = (!ordered).then(|| {
        tab.panes
            .iter()
            .enumerate()
            .map(|(index, pane)| (pane.id, index))
            .collect::<std::collections::HashMap<_, _>>()
    });
    let mut actions = Vec::new();
    for (region_index, (id, place)) in regions.panes.into_iter().enumerate() {
        let pane_index = if ordered {
            region_index
        } else {
            let Some(index) = positions.as_ref().and_then(|positions| positions.get(&id)) else {
                continue;
            };
            *index
        };
        let Some(pane) = tab.panes.get_mut(pane_index) else {
            continue;
        };
        pane.scrollback = scrollback_for_panes(pane_count);
        if let Some(parser) = &mut pane.parser {
            parser.screen_mut().set_scrollback_len(pane.scrollback);
        }
        let content = pane_content(pane.kind, pane_count, zoomed, place);
        if content.is_empty() || pane.kind == PaneKind::Chat {
            continue;
        }
        let (rows, cols) = (content.height, content.width);
        if let Some(parser) = &mut pane.parser {
            if !pane.ended && parser.screen().size() != (rows, cols) {
                parser.screen_mut().set_size(rows, cols);
                actions.push(effect(Operation::Resize {
                    pane: pane.id,
                    rows,
                    cols,
                }));
            }
        } else {
            pane.parser = Some(vt100::Parser::new_with_callbacks(
                rows,
                cols,
                pane.scrollback,
                Replies::default(),
            ));
            actions.push(effect(Operation::Spawn {
                pane: pane.id,
                cwd: pane.cwd.clone(),
                host: pane.host.clone(),
                requirements: pane.requirements.clone(),
                mux_session: pane.mux_session.clone(),
                mux_pane: pane.mux_pane.clone(),
                rows,
                cols,
                scrollback: pane.scrollback,
            }));
            for cmd in std::mem::take(&mut pane.pending_input) {
                actions.push(effect(Operation::Write {
                    pane: pane.id,
                    bytes: format!("{cmd}\r").into_bytes(),
                }));
            }
        }
    }
    actions
}

fn sync_all_layouts(
    state: &mut State,
    area: Option<Rect>,
    dock: TerminalDock,
    chat_shown: bool,
) -> Vec<Action> {
    let current = state.tab;
    let tabs = state.tabs.len();
    let mut actions = Vec::new();
    for tab in 0..tabs {
        state.tab = tab;
        actions.extend(sync_layout(state, area, dock, chat_shown));
    }
    state.tab = current.min(state.tabs.len().saturating_sub(1));
    actions
}

fn arrange_grid(state: &mut State, count: usize, cx: &UpdateCx) {
    let area = estimated_terminal_area(state, cx);
    let target = count.clamp(1, pane_capacity(area));
    state.open = true;
    if state.tabs.is_empty() {
        state.add_tab(cx, PaneKind::Chat);
    }
    while state.tabs[state.tab].panes.len() < target {
        let pane = state.pane(cx, PaneKind::Chat);
        state.tabs[state.tab].panes.push(pane);
    }
    let tab = &mut state.tabs[state.tab];
    while tab.panes.len() > target
        && let Some(index) = tab
            .panes
            .iter()
            .rposition(|pane| pane.kind == PaneKind::Chat && pane.session.is_none())
    {
        let removed = tab.panes.remove(index);
        if tab.orchestrator == Some(removed.id) {
            tab.orchestrator = None;
        }
    }
    tab.active = tab.active.min(tab.panes.len() - 1);
    let ids: Vec<PaneId> = tab.panes.iter().map(|pane| pane.id).collect();
    if let Some(splits) = Splits::grid_with_columns(&ids, fitted_grid_columns(ids.len(), area)) {
        tab.splits = splits;
    }
    tab.zoomed = false;
}

fn search_normalized(text: &str) -> String {
    text.to_lowercase().replace('ς', "σ")
}

fn search_scrollback_before(
    parser: &mut vt100::Parser<Replies>,
    query: &str,
    before: Option<usize>,
) -> Option<usize> {
    let needle = search_normalized(query);
    if needle.is_empty() {
        return None;
    }
    let screen = parser.screen_mut();
    let (rows, cols) = screen.size();
    let original = screen.scrollback();
    let furthest = screen.scrollback_rows();
    let start_offset = original.min(furthest);
    let cutoff = furthest.saturating_sub(start_offset) + usize::from(rows.saturating_sub(1));
    let mut normalized = String::new();
    let physical_rows = furthest + usize::from(rows);
    let mut row_positions = Vec::with_capacity(physical_rows);
    let mut physical_index = 0;
    {
        let mut contents = String::new();
        for row in screen.scrollback_row_views() {
            contents.clear();
            row.write_contents(&mut contents, 0, cols);
            row_positions.push((normalized.len(), physical_index));
            normalized.push_str(&search_normalized(&contents));
            if !row.wrapped() || row.exceeds(cols) {
                normalized.push('\n');
            }
            physical_index += 1;
        }
    }
    screen.set_scrollback(0);
    for (index, (contents, wrapped)) in screen.rows_detailed(0, cols).enumerate() {
        row_positions.push((normalized.len(), physical_index));
        normalized.push_str(&search_normalized(&contents));
        let row = u16::try_from(index).unwrap_or(u16::MAX);
        let clipped = screen.cell(row, cols).is_some();
        if !wrapped || clipped {
            normalized.push('\n');
        }
        physical_index += 1;
    }
    let mut matched_row = None;
    let row_at = |position: usize| {
        let index = row_positions.partition_point(|(start, _)| *start <= position);
        index
            .checked_sub(1)
            .and_then(|index| row_positions.get(index))
            .map(|(_, row)| *row)
    };
    let mut search_from = 0;
    while let Some(relative) = normalized
        .get(search_from..)
        .and_then(|text| text.find(&needle))
    {
        let start = search_from + relative;
        let end = start + needle.len();
        if let (Some(row), Some(end_row)) = (row_at(start), row_at(end.saturating_sub(1)))
            && end_row <= cutoff
            && end_row.saturating_sub(row) < usize::from(rows)
            && before.is_none_or(|before| row < before)
        {
            matched_row = Some(row);
        }
        search_from = start + normalized[start..].chars().next().map_or(1, char::len_utf8);
    }
    if let Some(row) = matched_row {
        screen.set_scrollback(start_offset.max(furthest.saturating_sub(row)));
        Some(row)
    } else {
        screen.set_scrollback(original);
        None
    }
}

#[cfg(test)]
fn search_scrollback(parser: &mut vt100::Parser<Replies>, query: &str) -> bool {
    search_scrollback_before(parser, query, None).is_some()
}

fn terminal_hint() -> Action {
    Action::StatusNote(
        "/spawn [--node host|auto] opens a shell or agent pane; /orchestrate controls worker panes"
            .into(),
    )
}

fn parse_attach_target(text: Option<&str>) -> Result<(String, String), String> {
    let text = text.unwrap_or("").trim();
    let mut parts = text.split_whitespace();
    let Some(host) = parts.next() else {
        return Err(
            "Use /remote-attach <host> [session[/pane]], for example /remote-attach builder 7f3a."
                .into(),
        );
    };
    let session = parts.next().unwrap_or("");
    if parts.next().is_some() || host.contains('@') || session.contains('@') {
        return Err("Use at most two arguments: /remote-attach <host> [session[/pane]].".into());
    }
    Ok((host.to_owned(), session.to_owned()))
}

fn display_host(host: &str) -> &str {
    host.split_once('@').map_or(host, |(host, _)| host)
}

fn short_id(id: &str) -> &str {
    let start = id.len().saturating_sub(6);
    id.get(start..).unwrap_or(id)
}

fn open_shell_pane(
    state: &mut State,
    cx: &UpdateCx,
    host: Option<String>,
    requirements: Vec<String>,
    label: Option<String>,
    pending_input: Vec<String>,
    mux_identity: Option<(String, String)>,
) {
    state.open = true;
    if state.tabs.is_empty() {
        let mut pane = state.pane(cx, PaneKind::Shell);
        pane.label = label;
        pane.host = host.clone();
        pane.requirements = requirements.clone();
        pane.mux_session = mux_identity.as_ref().map(|(session, _)| session.clone());
        pane.mux_pane = mux_identity.as_ref().map(|(_, pane)| pane.clone());
        pane.connection = if host.is_some() {
            PaneConnection::Connecting
        } else {
            PaneConnection::Local
        };
        pane.pending_input = pending_input;
        state.tab = 0;
        state.tabs.push(Tab {
            name: None,
            splits: Splits::Pane(pane.id),
            panes: vec![pane],
            active: 0,
            zoomed: false,
            orchestrator: None,
        });
    } else {
        let area = estimated_terminal_area(state, cx);
        let mut pane = state.pane(cx, PaneKind::Shell);
        pane.label = label;
        pane.host = host.clone();
        pane.requirements = requirements.clone();
        pane.mux_session = mux_identity.as_ref().map(|(session, _)| session.clone());
        pane.mux_pane = mux_identity.as_ref().map(|(_, pane)| pane.clone());
        pane.connection = if host.is_some() {
            PaneConnection::Connecting
        } else {
            PaneConnection::Local
        };
        pane.pending_input = pending_input;
        let tab = &mut state.tabs[state.tab];
        tab.panes.push(pane);
        tab.active = tab.panes.len() - 1;
        let ids: Vec<PaneId> = tab.panes.iter().map(|p| p.id).collect();
        let splits = if ids.len() <= pane_capacity(area) {
            Splits::grid(&ids)
        } else {
            Splits::grid_with_columns(&ids, fitted_grid_columns(ids.len(), area))
        };
        if let Some(splits) = splits {
            tab.splits = splits;
        }
        tab.zoomed = false;
    }
}

fn parse_requirement(value: &str) -> Result<String, String> {
    let valid = ["tag:", "repo:", "os:", "arch:"].iter().any(|prefix| {
        value.strip_prefix(prefix).is_some_and(|item| {
            !item.is_empty()
                && item
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
    });
    if valid {
        Ok(value.to_owned())
    } else {
        Err("--require needs tag:<name>, repo:<name>, os:<name>, or arch:<name>".into())
    }
}

type ParsedSpawnTarget = (Option<String>, Vec<String>, Option<String>);

fn parse_spawn_target(arg: Option<&str>) -> Result<ParsedSpawnTarget, String> {
    let Some(mut rest) = arg.map(str::trim).filter(|arg| !arg.is_empty()) else {
        return Ok((None, Vec::new(), None));
    };
    let mut host = None;
    if let Some(after) = rest.strip_prefix("--node=") {
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        let name = &after[..end];
        if name.is_empty() {
            return Err("--node needs a host name".into());
        }
        host = Some(name.to_owned());
        rest = after[end..].trim_start();
    } else if rest == "--node" || rest.starts_with("--node ") || rest.starts_with("--node	") {
        rest = rest[6..].trim_start();
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let name = &rest[..end];
        if name.is_empty() {
            return Err("--node needs a host name".into());
        }
        host = Some(name.to_owned());
        rest = rest[end..].trim_start();
    }

    let mut requirements = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix("--require=") {
            let end = after.find(char::is_whitespace).unwrap_or(after.len());
            requirements.push(parse_requirement(&after[..end])?);
            rest = after[end..].trim_start();
        } else if rest == "--require"
            || rest.starts_with("--require ")
            || rest.starts_with("--require	")
        {
            rest = rest[9..].trim_start();
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let value = &rest[..end];
            if value.is_empty() {
                return Err(
                    "--require needs tag:<name>, repo:<name>, os:<name>, or arch:<name>".into(),
                );
            }
            requirements.push(parse_requirement(value)?);
            rest = rest[end..].trim_start();
        } else {
            break;
        }
    }
    if !requirements.is_empty() && host.as_deref() != Some("auto") {
        return Err("--require can only be used with --node auto".into());
    }
    let command = (!rest.is_empty()).then(|| rest.to_owned());
    Ok((host, requirements, command))
}

fn close_pane_at(
    state: &mut State,
    tab_index: usize,
    pane_index: usize,
    actions: &mut Vec<Action>,
) {
    if tab_index >= state.tabs.len() || pane_index >= state.tabs[tab_index].panes.len() {
        return;
    }
    let tab = &mut state.tabs[tab_index];
    let pane = tab.panes.remove(pane_index);
    if tab.orchestrator == Some(pane.id) {
        tab.orchestrator = None;
    }
    actions.push(effect(Operation::Close(pane.id)));
    if tab.panes.is_empty() {
        let selected_tab = state.tab;
        state.tabs.remove(tab_index);
        state.tab = if tab_index < selected_tab {
            selected_tab - 1
        } else {
            selected_tab.min(state.tabs.len().saturating_sub(1))
        };
        state.open = !state.tabs.is_empty();
    } else {
        if let Some(splits) = tab.splits.clone().without(pane.id) {
            tab.splits = splits;
        }
        if tab.active > pane_index {
            tab.active -= 1;
        } else {
            tab.active = tab.active.min(tab.panes.len() - 1);
        }
        tab.zoomed &= tab.panes.len() > 1;
    }
}

fn search_result_action(found: bool, repeated: bool) -> Action {
    Action::Notify(Notice {
        level: if found {
            NoticeLevel::Success
        } else {
            NoticeLevel::Info
        },
        text: if found {
            if repeated {
                "Previous terminal scrollback match found.".into()
            } else {
                "Terminal scrollback match found.".into()
            }
        } else {
            "No terminal scrollback match.".into()
        },
    })
}

const VIEWPORT_ANCHOR_ROWS: usize = 8;

// Row hashes let the persisted layout anchor a viewport without storing
// terminal contents on disk.
fn viewport_row_hash(row: &str) -> u64 {
    xxhash_rust::xxh64::xxh64(row.trim_end().as_bytes(), 0)
}

fn viewport_anchor(screen: &vt100::Screen) -> Vec<u64> {
    let (rows, cols) = screen.size();
    let immutable_rows = usize::from(rows)
        .min(screen.scrollback())
        .min(VIEWPORT_ANCHOR_ROWS);
    if immutable_rows < 3 {
        return Vec::new();
    }
    let mut hashes = Vec::with_capacity(immutable_rows);
    let mut non_blank = false;
    screen.fold_rows_limited(0, cols, immutable_rows, (), |(), row| {
        non_blank |= !row.trim().is_empty();
        hashes.push(viewport_row_hash(row));
    });
    if non_blank { hashes } else { Vec::new() }
}

fn viewport_anchor_matches_at_offset(
    screen: &mut vt100::Screen,
    offset: usize,
    anchor: &[u64],
) -> bool {
    if anchor.len() < 3 {
        return true;
    }
    let original = screen.scrollback();
    screen.set_scrollback(offset);
    let (_, cols) = screen.size();
    let mut index = 0;
    let mut matches = true;
    screen.fold_rows_limited(0, cols, anchor.len(), (), |(), row| {
        matches &= viewport_row_hash(row) == anchor[index];
        index += 1;
    });
    let matches = matches && index == anchor.len();
    screen.set_scrollback(original);
    matches
}

struct ViewportAnchorSearch<'a> {
    anchor: &'a [u64],
    window: std::collections::VecDeque<u64>,
    rows_seen: usize,
    first_match: Option<usize>,
    ambiguous: bool,
}

impl<'a> ViewportAnchorSearch<'a> {
    fn new(anchor: &'a [u64]) -> Self {
        Self {
            anchor,
            window: std::collections::VecDeque::with_capacity(anchor.len()),
            rows_seen: 0,
            first_match: None,
            ambiguous: false,
        }
    }

    fn push(&mut self, row: u64) {
        if self.window.len() == self.anchor.len() {
            self.window.pop_front();
        }
        self.window.push_back(row);
        self.rows_seen += 1;
        if self.window.len() == self.anchor.len() && self.window.iter().eq(self.anchor.iter()) {
            let index = self.rows_seen - self.anchor.len();
            if self.first_match.is_some() {
                self.ambiguous = true;
            } else {
                self.first_match = Some(index);
            }
        }
    }

    fn unique_match(self) -> Option<usize> {
        if self.ambiguous {
            None
        } else {
            self.first_match
        }
    }
}

fn anchored_scrollback_offset(screen: &vt100::Screen, anchor: &[u64]) -> Option<usize> {
    if anchor.len() < 3 || screen.scrollback() != 0 {
        return None;
    }
    let (_, cols) = screen.size();
    let mut search = ViewportAnchorSearch::new(anchor);
    screen.fold_scrollback_rows(0, cols, (), |(), row| {
        search.push(viewport_row_hash(row));
    });
    screen.fold_rows(0, cols, (), |(), row| {
        search.push(viewport_row_hash(row));
    });
    let index = search.unique_match()?;
    screen.scrollback_rows().checked_sub(index)
}

fn replacement_parser_preserving_scrollback(
    existing: Option<&mut vt100::Parser<Replies>>,
    rows: u16,
    cols: u16,
    scrollback: usize,
) -> vt100::Parser<Replies> {
    let mut parser = vt100::Parser::new_with_callbacks(rows, cols, scrollback, Replies::default());
    if scrollback > 0
        && let Some(existing) = existing
    {
        existing
            .screen_mut()
            .take_scrollback_into(parser.screen_mut());
    }
    parser
}

fn copyable_text(
    parser: &mut vt100::Parser<Replies>,
    width: u16,
    include_scrollback: bool,
) -> String {
    let screen = parser.screen_mut();
    let original = screen.scrollback();
    if include_scrollback {
        screen.set_scrollback(0);
    }
    let mut text = String::new();
    {
        let screen = &*screen;
        if include_scrollback {
            for row in screen.scrollback_row_views() {
                row.write_contents(&mut text, 0, width);
                if !row.wrapped() {
                    text.push('\n');
                }
            }
        }
        for row in 0..screen.size().0 {
            screen.write_row_contents(&mut text, row, 0, width);
            if !screen.row_wrapped(row) {
                text.push('\n');
            }
        }
    }
    screen.set_scrollback(original);
    let trimmed = text.trim_end().len();
    text.truncate(trimmed);
    text
}

fn copy_terminal_text(state: &mut State, layout: &Layout, include_scrollback: bool) -> String {
    if !state.open {
        return String::new();
    }
    let active = state
        .tabs
        .get(state.tab)
        .and_then(|tab| tab.panes.get(tab.active))
        .map(|pane| pane.id);
    let width = active
        .and_then(|active| {
            panes(state, layout)
                .into_iter()
                .find(|pane| pane.id == active)
                .map(|pane| pane.area.width)
        })
        .filter(|width| *width > 0);
    let Some(width) = width else {
        return String::new();
    };
    state
        .active()
        .and_then(|pane| pane.parser.as_mut())
        .map(|parser| copyable_text(parser, width, include_scrollback))
        .unwrap_or_default()
}

fn command(state: &mut State, command: &Command, cx: &UpdateCx) -> Vec<Action> {
    let mut actions = Vec::new();
    match command.id.as_str() {
        "terminal.toggle" => {
            state.open = !state.open;
            if state.open && state.tabs.is_empty() {
                state.add_tab(cx, PaneKind::Chat);
                actions.push(terminal_hint());
            }
        }
        "terminal.grid" => {
            let parsed = command
                .arg
                .as_deref()
                .map(str::trim)
                .filter(|arg| !arg.is_empty())
                .map(str::parse::<usize>);
            if let Some(Err(_)) = parsed {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Warning,
                    text: "Use a positive chat count, for example /grid 6.".into(),
                })];
            }
            let Some(count) = parsed.transpose().ok().flatten() else {
                return vec![Action::OpenPicker(Spec {
                    title: "Split the right side into how many chats? Type any count.".into(),
                    kind: Kind::Input {
                        initial: String::new(),
                    },
                    purpose: Purpose::Module {
                        owner: "terminal",
                        tag: "grid".into(),
                    },
                })];
            };
            arrange_grid(state, count, cx);
            actions.push(terminal_hint());
            actions.push(Action::Effect(Effect::SavePrefs));
            let panes = state.tabs[state.tab].panes.len();
            actions.push(Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: format!("{panes} chats on the right. Ctrl+Shift+B hides the main chat."),
            }));
        }
        "terminal.orchestrate" => {
            let arg = command.arg.as_deref().map(str::trim).unwrap_or("");
            if matches!(arg.to_ascii_lowercase().as_str(), "off" | "clear" | "none") {
                for tab in &mut state.tabs {
                    tab.orchestrator = None;
                }
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Terminal orchestrator cleared.".into(),
                })];
            }
            let current = state.tab;
            let Some((index, id, label, kind, was_orchestrator)) =
                state.tabs.get(current).and_then(|tab| {
                    let index = if arg.is_empty() {
                        Some(tab.active)
                    } else {
                        match arg.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
                            Some(index) if index < tab.panes.len() => Some(index),
                            _ => None,
                        }
                    }?;
                    let pane = &tab.panes[index];
                    Some((
                        index,
                        pane.id,
                        pane.label
                            .clone()
                            .unwrap_or_else(|| format!("pane {}", index + 1)),
                        pane.kind,
                        tab.orchestrator == Some(pane.id),
                    ))
                })
            else {
                return vec![Action::Notify(Notice {
                    level: if state.tabs.is_empty() {
                        NoticeLevel::Info
                    } else {
                        NoticeLevel::Warning
                    },
                    text: if state.tabs.is_empty() {
                        "Open a terminal pane before choosing an orchestrator.".into()
                    } else {
                        "Use /orchestrate, /orchestrate <pane-number>, or /orchestrate off.".into()
                    },
                })];
            };
            let clearing = arg.is_empty() && was_orchestrator;
            for (tab_index, tab) in state.tabs.iter_mut().enumerate() {
                tab.orchestrator = (tab_index == current && !clearing).then_some(id);
                if tab_index == current {
                    tab.active = index;
                }
            }
            state.open = true;
            actions.push(Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: if clearing {
                    format!("{label} is no longer the orchestrator.")
                } else {
                    if kind == PaneKind::Chat {
                        format!("{label} is the orchestrator. Its prompts also go to the other chat panes.")
                    } else {
                        format!(
                            "{label} is the orchestrator. Its terminal input goes to the other shell panes."
                        )
                    }
                },
            }));
        }
        "terminal.broadcast" => {
            if let Some(cmd) = command
                .arg
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if cmd.eq_ignore_ascii_case("off") {
                    state.broadcast = false;
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Sync input off.".into(),
                    })];
                }
                if cmd.eq_ignore_ascii_case("on") {
                    state.broadcast = true;
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "Sync input on. Typing goes to every shell.".into(),
                    })];
                }
                let mut sent = 0usize;
                for tab in &mut state.tabs {
                    for pane in &mut tab.panes {
                        if pane.ended
                            || pane.kind == PaneKind::Chat
                            || tab.orchestrator == Some(pane.id)
                        {
                            continue;
                        }
                        if pane.parser.is_some() {
                            actions.push(effect(Operation::Write {
                                pane: pane.id,
                                bytes: format!("{cmd}\r").into_bytes(),
                            }));
                        } else {
                            pane.pending_input.push(cmd.to_owned());
                        }
                        sent += 1;
                    }
                }
                actions.push(Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: if sent == 0 {
                        "Open worker terminals first (e.g. /spawn) before broadcasting.".into()
                    } else {
                        format!("Broadcasting `{cmd}` to {sent} pane(s).")
                    },
                }));
                return actions;
            }
            state.broadcast = !state.broadcast;
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: if state.broadcast {
                    "Sync input on. Typing goes to every shell.".into()
                } else {
                    "Sync input off.".into()
                },
            })];
        }
        "terminal.attach" => {
            if command
                .arg
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
            {
                if state.remote_sessions.is_empty() {
                    return vec![Action::OpenPicker(Spec {
                        title:
                            "Attach to which remote mux session? Type `<host> [session[/pane]]`."
                                .into(),
                        kind: Kind::Input {
                            initial: String::new(),
                        },
                        purpose: Purpose::Module {
                            owner: "terminal",
                            tag: "remote-attach".into(),
                        },
                    })];
                }
                let items = state
                    .remote_sessions
                    .iter()
                    .map(|choice| {
                        let target_session = choice.pane.as_ref().map_or_else(
                            || choice.session.clone(),
                            |pane| format!("{}/{pane}", choice.session),
                        );
                        let display_session = choice.pane.as_ref().map_or_else(
                            || short_id(&choice.session).to_owned(),
                            |pane| format!("{}/{}", short_id(&choice.session), short_id(pane)),
                        );
                        let mut detail = format!(
                            "{}{} · {} pane{}",
                            if choice.online { "" } else { "offline · " },
                            choice.label.as_deref().unwrap_or("unlabeled"),
                            choice.panes,
                            if choice.panes == 1 { "" } else { "s" }
                        );
                        if let Some(pane) = &choice.pane {
                            detail.push_str(&format!(" · pane {}", short_id(pane)));
                        }
                        if let Some(seconds) = choice.age_seconds {
                            let age = if seconds < 60 {
                                "just now".to_owned()
                            } else if seconds < 3600 {
                                format!("{}m ago", seconds / 60)
                            } else {
                                format!("{}h ago", seconds / 3600)
                            };
                            detail.push_str(&format!(" · updated {age}"));
                        }
                        crate::picker::Item::new(
                            format!("{} {}", choice.host, target_session),
                            format!("{}:{}", choice.host, display_session),
                        )
                        .detail(detail)
                        .search(&format!(
                            "{} {} {} {} {} {}",
                            choice.host,
                            target_session,
                            display_session,
                            choice.label.as_deref().unwrap_or(""),
                            choice.pane.as_deref().unwrap_or(""),
                            if choice.online { "online" } else { "offline" }
                        ))
                    })
                    .collect::<Vec<_>>();
                return vec![Action::OpenPicker(Spec {
                    title: "Attach to which remote mux session?".into(),
                    kind: Kind::Search {
                        items: items.into(),
                        initial: String::new(),
                    },
                    purpose: Purpose::Module {
                        owner: "terminal",
                        tag: "remote-attach".into(),
                    },
                })];
            }
            let (host, session) = match parse_attach_target(command.arg.as_deref()) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Warning,
                        text: error,
                    })];
                }
            };
            let label = if session.is_empty() {
                host.clone()
            } else {
                format!("{host}:{session}")
            };
            open_shell_pane(
                state,
                cx,
                Some(format!("{host}@{session}")),
                Vec::new(),
                Some(label),
                Vec::new(),
                None,
            );
            actions.push(Action::Effect(Effect::SavePrefs));
        }
        "terminal.spawn" => {
            let (host, requirements, cmd) = match parse_spawn_target(command.arg.as_deref()) {
                Ok(parsed) => parsed,
                Err(error) => {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Warning,
                        text: error,
                    })];
                }
            };
            let label = cmd
                .as_deref()
                .and_then(|c| c.split_whitespace().next())
                .map(str::to_owned)
                .or_else(|| host.clone());
            open_shell_pane(
                state,
                cx,
                host,
                requirements,
                label,
                cmd.into_iter().collect(),
                None,
            );
            actions.push(Action::Effect(Effect::SavePrefs));
        }
        "terminal.focusPane" => {
            if let Some(index) = command
                .arg
                .as_deref()
                .and_then(|arg| arg.trim().parse::<usize>().ok())
                .and_then(|index| index.checked_sub(1))
                && let Some(tab) = state.tabs.get_mut(state.tab)
                && index < tab.panes.len()
            {
                tab.active = index;
                state.open = true;
            } else {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Type the pane number after /pane, for example /pane 2.".into(),
                })];
            }
        }
        "terminal.renamePane" => {
            if let Some(name) = command
                .arg
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(pane) = state.active() {
                    pane.manual_label = true;
                    pane.label = Some(name.to_owned());
                }
                return Vec::new();
            }
            let initial = state
                .active()
                .and_then(|pane| pane.label.clone())
                .unwrap_or_default();
            return vec![Action::OpenPicker(Spec {
                title: "Rename active terminal pane".into(),
                kind: Kind::Input { initial },
                purpose: Purpose::Module {
                    owner: "terminal",
                    tag: "rename".into(),
                },
            })];
        }
        "terminal.new" | "terminal.newShell" => {
            let kind = if command.id == "terminal.newShell" {
                PaneKind::Shell
            } else {
                PaneKind::Chat
            };
            state.open = true;
            state.add_tab(cx, kind);
            if let Some(cwd) = command.arg.as_deref().filter(|arg| !arg.is_empty())
                && let Some(pane) = state.active()
            {
                pane.cwd = Some(PathBuf::from(cwd));
            }
            actions.push(terminal_hint());
        }
        "terminal.stopAll" => {
            let mut stopped = 0usize;
            for tab_index in (0..state.tabs.len()).rev() {
                let shell_panes: Vec<usize> = state.tabs[tab_index]
                    .panes
                    .iter()
                    .enumerate()
                    .filter(|(_, pane)| pane.kind == PaneKind::Shell)
                    .map(|(index, _)| index)
                    .collect();
                for pane_index in shell_panes.into_iter().rev() {
                    close_pane_at(state, tab_index, pane_index, &mut actions);
                    stopped += 1;
                }
            }
            if state.tabs.is_empty() {
                actions.push(Action::Focus(Focus::Composer));
            }
            actions.push(Action::Notify(hl_core::Notice {
                level: hl_core::NoticeLevel::Info,
                text: if stopped == 0 {
                    "No background terminals running.".into()
                } else {
                    format!("Stopped {stopped} background terminal(s).")
                },
            }));
        }
        "terminal.split"
        | "terminal.splitDown"
        | "terminal.splitShell"
        | "terminal.splitShellDown" => {
            let axis =
                if command.id == "terminal.splitDown" || command.id == "terminal.splitShellDown" {
                    SplitAxis::Rows
                } else {
                    SplitAxis::Columns
                };
            let kind =
                if command.id == "terminal.splitShell" || command.id == "terminal.splitShellDown" {
                    PaneKind::Shell
                } else {
                    PaneKind::Chat
                };
            let fits = |tab: &Tab| {
                let Some(area) = cx.layout.terminal.filter(|_| state.open) else {
                    return !state.open;
                };
                let active = tab.panes[tab.active].id;
                let surface =
                    surface_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);
                terminal_regions_in_content(surface.content, &tab.splits, active, false)
                    .panes
                    .into_iter()
                    .find(|(id, _)| *id == active)
                    .is_some_and(|(_, pane_area)| match axis {
                        SplitAxis::Columns => pane_area.width >= MIN_PANE_WIDTH,
                        SplitAxis::Rows => pane_area.height >= MIN_PANE_HEIGHT,
                    })
            };
            let mut created = false;
            if state.tabs.is_empty() {
                state.add_tab(cx, kind);
                created = true;
            } else if let Some(tab) = state.tabs.get(state.tab)
                && tab.panes.len() < split_capacity(state, cx)
                && fits(tab)
            {
                let cwd = tab.panes[tab.active].cwd.clone();
                let host = (kind == PaneKind::Shell)
                    .then(|| tab.panes[tab.active].host.clone())
                    .flatten();
                let requirements = if kind == PaneKind::Shell {
                    tab.panes[tab.active].requirements.clone()
                } else {
                    Vec::new()
                };
                let mut pane = state.pane(cx, kind);
                pane.cwd = cwd;
                pane.host = host;
                pane.requirements = requirements;
                pane.connection = if pane.host.is_some() {
                    PaneConnection::Connecting
                } else {
                    PaneConnection::Local
                };
                let tab = &mut state.tabs[state.tab];
                tab.splits.split(tab.panes[tab.active].id, pane.id, axis);
                tab.active += 1;
                tab.panes.insert(tab.active, pane);
                tab.zoomed = false;
                created = true;
            }
            if created {
                actions.push(terminal_hint());
            }
            state.open = true;
        }
        "terminal.zoom" => {
            if let Some(tab) = state.tabs.get_mut(state.tab)
                && tab.panes.len() > 1
            {
                tab.zoomed = !tab.zoomed;
            }
        }
        "terminal.focusLeft"
        | "terminal.focusRight"
        | "terminal.focusUp"
        | "terminal.focusDown" => {
            let direction = match command.id.as_str() {
                "terminal.focusLeft" => Direction::Left,
                "terminal.focusRight" => Direction::Right,
                "terminal.focusUp" => Direction::Up,
                _ => Direction::Down,
            };
            if let Some(area) = cx.layout.terminal {
                let surface =
                    surface_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);
                if let Some(tab) = state.tabs.get_mut(state.tab) {
                    let active = tab.panes[tab.active].id;
                    let regions =
                        terminal_regions_in_content(surface.content, &tab.splits, active, false);
                    if let Some(id) = terminal_neighbor(&regions.panes, active, direction)
                        && let Some(index) = tab.panes.iter().position(|pane| pane.id == id)
                    {
                        tab.active = index;
                        if let Some(agent) = tab.panes[index].agent.as_mut() {
                            agent.mark_seen();
                        }
                    }
                }
            }
        }
        "terminal.stopTask" => {
            if let Some(id) = command
                .arg
                .as_deref()
                .and_then(|arg| arg.trim().parse::<u64>().ok())
            {
                let target = PaneId::from_number(id);
                let mut found = false;
                for tab_index in 0..state.tabs.len() {
                    let Some(pane_index) = state.tabs[tab_index]
                        .panes
                        .iter()
                        .position(|pane| pane.id == target && pane.kind == PaneKind::Shell)
                    else {
                        continue;
                    };
                    let tab = &mut state.tabs[tab_index];
                    let pane = tab.panes.remove(pane_index);
                    if tab.orchestrator == Some(pane.id) {
                        tab.orchestrator = None;
                    }
                    actions.push(effect(Operation::Close(pane.id)));
                    if tab.panes.is_empty() {
                        state.tabs.remove(tab_index);
                        if tab_index < state.tab {
                            state.tab -= 1;
                        } else {
                            state.tab = state.tab.min(state.tabs.len().saturating_sub(1));
                        }
                        state.open = !state.tabs.is_empty();
                    } else {
                        if let Some(splits) = tab.splits.clone().without(pane.id) {
                            tab.splits = splits;
                        }
                        if pane_index < tab.active {
                            tab.active -= 1;
                        } else {
                            tab.active = tab.active.min(tab.panes.len() - 1);
                        }
                        tab.zoomed &= tab.panes.len() > 1;
                    }
                    actions.push(Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: format!(
                            "Stopped {}.",
                            pane.label.unwrap_or_else(|| format!("Shell {id}"))
                        ),
                    }));
                    found = true;
                    break;
                }
                if !found {
                    actions.push(Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "That background terminal is no longer running.".into(),
                    }));
                }
            }
        }
        "terminal.scrollPageUp"
        | "terminal.scrollPageDown"
        | "terminal.scrollStart"
        | "terminal.scrollLatest" => {
            let Some(pane) = state.active() else {
                return Vec::new();
            };
            let pane_id = pane.id;
            let ended = pane.ended;
            let Some(parser) = pane.parser.as_mut() else {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Open a shell terminal before scrolling it.".into(),
                })];
            };
            if parser.screen().alternate_screen() {
                let key = match command.id.as_str() {
                    "terminal.scrollPageUp" => KeyCode::PageUp,
                    "terminal.scrollPageDown" => KeyCode::PageDown,
                    "terminal.scrollStart" => KeyCode::Home,
                    _ => KeyCode::End,
                };
                if !ended
                    && let Some(bytes) = key_bytes(
                        KeyEvent::new(key, KeyModifiers::NONE),
                        parser.screen().application_cursor(),
                    )
                {
                    return vec![effect(Operation::Write {
                        pane: pane_id,
                        bytes,
                    })];
                }
                return Vec::new();
            }
            let screen = parser.screen_mut();
            let page = usize::from(screen.size().0).max(1);
            let offset = screen.scrollback();
            let next = match command.id.as_str() {
                "terminal.scrollPageUp" => offset.saturating_add(page),
                "terminal.scrollPageDown" => offset.saturating_sub(page),
                "terminal.scrollStart" => usize::MAX,
                _ => 0,
            };
            screen.set_scrollback(next);
        }
        "terminal.searchAgain" => {
            let Some(pane) = state.active() else {
                return Vec::new();
            };
            let Some(query) = pane.search_query.clone() else {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Search terminal scrollback first.".into(),
                })];
            };
            let found = pane
                .parser
                .as_mut()
                .and_then(|parser| search_scrollback_before(parser, &query, pane.search_match));
            pane.search_match = found;
            return vec![search_result_action(found.is_some(), true)];
        }
        "terminal.search" => {
            if !state.open
                || state
                    .active()
                    .and_then(|pane| pane.parser.as_ref())
                    .is_none()
            {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Open a shell terminal before searching scrollback.".into(),
                })];
            }
            let initial = state
                .active()
                .and_then(|pane| pane.search_query.clone())
                .unwrap_or_default();
            return vec![Action::OpenPicker(Spec {
                title: "Search terminal scrollback".into(),
                kind: Kind::Input { initial },
                purpose: Purpose::Module {
                    owner: "terminal",
                    tag: "search".into(),
                },
            })];
        }
        "terminal.copy" | "terminal.copyAll" => {
            let all = command.id == "terminal.copyAll";
            let text = copy_terminal_text(state, cx.layout, all);
            if text.trim().is_empty() {
                actions.push(Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: if all {
                        "The focused terminal has no text to copy.".into()
                    } else {
                        "The focused terminal has no visible text to copy.".into()
                    },
                }));
            } else {
                actions.push(Action::Effect(Effect::CopyText(text)));
            }
        }
        "terminal.clear" => {
            if !state.open {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: "Open a shell terminal before clearing it.".into(),
                })];
            }
            let pane_count = state.tabs.get(state.tab).map_or(1, |tab| tab.panes.len());
            if let Some(parser) = state.active().and_then(|pane| pane.parser.as_mut()) {
                let (rows, cols) = parser.screen().size();
                let (cursor_row, cursor_col) = parser.screen().cursor_position();
                let input_modes = parser.screen().input_mode_formatted();
                let autowrap = parser.screen().autowrap();
                let insert_mode = parser.screen().insert_mode();
                let newline_mode = parser.screen().newline_mode();
                let mut cleared = vt100::Parser::new_with_callbacks(
                    rows,
                    cols,
                    scrollback_for_panes(pane_count),
                    Replies::default(),
                );
                cleared.process(&input_modes);
                if !autowrap {
                    cleared.process(b"\x1b[?7l");
                }
                if insert_mode {
                    cleared.process(b"\x1b[4h");
                }
                if newline_mode {
                    cleared.process(b"\x1b[20h");
                }
                cleared.process(format!("\x1b[{};{}H", cursor_row + 1, cursor_col + 1).as_bytes());
                *parser = cleared;
            }
        }
        "terminal.close" => {
            if let Some(tab) = state.tabs.get(state.tab) {
                let pane_index = command
                    .arg
                    .as_deref()
                    .and_then(|arg| arg.parse::<u64>().ok())
                    .and_then(|id| tab.panes.iter().position(|pane| pane.id == PaneId(id)))
                    .unwrap_or(tab.active);
                close_pane_at(state, state.tab, pane_index, &mut actions);
            }
        }
        "terminal.selectTab" => {
            if let Some(index) = command
                .arg
                .as_deref()
                .and_then(|arg| arg.parse::<usize>().ok())
                .and_then(|index| index.checked_sub(1))
                && index < state.tabs.len()
            {
                state.tab = index;
            }
        }
        "terminal.selectPane" => {
            if let Some(id) = command
                .arg
                .as_deref()
                .and_then(|arg| arg.parse::<u64>().ok())
                && let Some(tab) = state.tabs.get_mut(state.tab)
                && let Some(index) = tab.panes.iter().position(|pane| pane.id == PaneId(id))
            {
                tab.active = index;
            }
        }
        "terminal.nextTab" | "terminal.prevTab" => {
            let count = state.tabs.len();
            if count > 0 {
                let step = if command.id == "terminal.nextTab" {
                    1
                } else {
                    count - 1
                };
                state.tab = (state.tab + step) % count;
            }
        }
        "terminal.nextPane" => {
            if let Some(tab) = state.tabs.get_mut(state.tab) {
                tab.active = (tab.active + 1) % tab.panes.len();
                if let Some(agent) = tab.panes[tab.active].agent.as_mut() {
                    agent.mark_seen();
                }
            }
        }
        "terminal.prefix" => {
            if state.open {
                state.mode = match state.mode {
                    modes::TerminalMode::Prefix => modes::TerminalMode::Normal,
                    _ => modes::TerminalMode::Prefix,
                };
            }
            return Vec::new();
        }
        "terminal.goto" => {
            state.open = true;
            state.mode = modes::TerminalMode::Normal;
            state.context_menu = None;
            state.machines_modal = None;
            state.goto = Some(overlays::GotoPicker::default());
            return vec![Action::Focus(Focus::Terminal)];
        }
        "terminal.machines" => {
            state.open = true;
            state.mode = modes::TerminalMode::Normal;
            state.context_menu = None;
            state.goto = None;
            state.machines_modal = Some(overlays::MachinesModal::default());
            return vec![
                Action::Focus(Focus::Terminal),
                Action::Effect(Effect::RefreshRemoteHosts),
            ];
        }
        "terminal.popup" => {
            return toggle_popup(state, cx);
        }
        "terminal.copyMode" => {
            if let Some(pane) = state.active()
                && let Some(parser) = pane.parser.as_ref()
            {
                state.mode = modes::TerminalMode::Copy(modes::CopyState::enter(parser.screen()));
            }
            return Vec::new();
        }
        "terminal.resizeMode" => {
            if state.open {
                state.mode = modes::TerminalMode::Resize;
            }
            return Vec::new();
        }
        "terminal.toggleRail" => {
            state.rail_open = !state.rail_open;
            actions.push(Action::Effect(Effect::SavePrefs));
        }
        "terminal.toggleTabBar" => {
            state.tab_bar_bottom = !state.tab_bar_bottom;
            actions.push(Action::Effect(Effect::SavePrefs));
        }
        "terminal.toggleSymbols" => {
            state.distinct_symbols = !state.distinct_symbols;
            actions.push(Action::Effect(Effect::SavePrefs));
        }
        "terminal.renameTab" => {
            if let Some(tab) = state.tabs.get(state.tab) {
                let current = tab.name.clone().unwrap_or_default();
                return vec![Action::OpenPicker(Spec {
                    title: "Rename active terminal tab".into(),
                    kind: Kind::Input { initial: current },
                    purpose: Purpose::Module {
                        owner: "terminal",
                        tag: "rename-tab".into(),
                    },
                })];
            }
            return Vec::new();
        }
        "terminal.swapLeft" | "terminal.swapRight" | "terminal.swapUp" | "terminal.swapDown" => {
            let direction = match command.id.as_str() {
                "terminal.swapLeft" => Direction::Left,
                "terminal.swapRight" => Direction::Right,
                "terminal.swapUp" => Direction::Up,
                _ => Direction::Down,
            };
            if let Some(area) = cx.layout.terminal {
                let surface =
                    surface_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);
                if let Some(tab) = state.tabs.get_mut(state.tab) {
                    let active = tab.panes[tab.active].id;
                    let regions =
                        terminal_regions_in_content(surface.content, &tab.splits, active, false);
                    if let Some(neighbor) = terminal_neighbor(&regions.panes, active, direction) {
                        tab.splits.swap(active, neighbor);
                    }
                }
            }
        }
        _ => return actions,
    }
    actions.push(Action::Focus(if state.open {
        Focus::Terminal
    } else {
        Focus::Composer
    }));
    if state.open {
        actions.extend(sync_layout(
            state,
            cx.layout.terminal,
            cx.layout.terminal_dock,
            cx.layout.chat_shown,
        ));
    }
    actions
}

fn fanout_input(
    state: &mut State,
    encode: impl Fn(&mut vt100::Parser<Replies>) -> Option<Vec<u8>>,
    reset_scrollback: bool,
) -> Option<Vec<Action>> {
    let active = state
        .tabs
        .get(state.tab)
        .and_then(|tab| tab.panes.get(tab.active))
        .map(|pane| (pane.id, pane.kind));
    let orchestrating = active.is_some_and(|(id, kind)| {
        kind == PaneKind::Shell
            && state
                .tabs
                .get(state.tab)
                .is_some_and(|tab| tab.orchestrator == Some(id))
    });
    if !state.broadcast && !orchestrating {
        return None;
    }
    let current = state.tab;
    let mut actions = Vec::new();
    for (tab_index, tab) in state.tabs.iter_mut().enumerate() {
        if orchestrating && !state.broadcast && tab_index != current {
            continue;
        }
        for pane in &mut tab.panes {
            if pane.ended || pane.kind == PaneKind::Chat || tab.orchestrator == Some(pane.id) {
                continue;
            }
            let Some(parser) = &mut pane.parser else {
                continue;
            };
            if let Some(bytes) = encode(parser) {
                if reset_scrollback {
                    parser.screen_mut().set_scrollback(0);
                }
                actions.push(effect(Operation::Write {
                    pane: pane.id,
                    bytes,
                }));
            }
        }
    }
    if actions.is_empty()
        && orchestrating
        && let Some((id, _)) = active
        && let Some(pane) = state.by_id(id)
        && let Some(parser) = &mut pane.parser
        && let Some(bytes) = encode(parser)
    {
        parser.screen_mut().set_scrollback(0);
        actions.push(effect(Operation::Write { pane: id, bytes }));
    }
    Some(actions)
}

fn focus_capable_active_pane(state: &State) -> Option<PaneId> {
    if !state.open {
        return None;
    }
    let tab = state.tabs.get(state.tab)?;
    tab.panes.get(tab.active).map(|pane| pane.id)
}

fn effective_terminal_focus(state: &State) -> bool {
    state.window_focused && state.surface_focused
}

fn focus_transition_actions(
    state: &mut State,
    before: Option<PaneId>,
    after: Option<PaneId>,
) -> Vec<Action> {
    if before == after || !effective_terminal_focus(state) {
        return Vec::new();
    }
    let mut actions = Vec::new();
    for (pane_id, focused) in [(before, false), (after, true)] {
        let Some(pane_id) = pane_id else {
            continue;
        };
        if let Some(pane) = state.by_id(pane_id)
            && pane
                .parser
                .as_ref()
                .is_some_and(|parser| parser.screen().focus_reporting())
        {
            actions.push(effect(Operation::Write {
                pane: pane.id,
                bytes: if focused {
                    b"\x1b[I".to_vec()
                } else {
                    b"\x1b[O".to_vec()
                },
            }));
        }
    }
    actions
}

fn focus_reporting_input_actions(state: &mut State, focused: bool) -> Vec<Action> {
    let bytes = if focused {
        b"\x1b[I".as_slice()
    } else {
        b"\x1b[O".as_slice()
    };
    if let Some(pane) = state.active()
        && !pane.ended
        && let Some(parser) = &mut pane.parser
        && parser.screen().focus_reporting()
    {
        return vec![effect(Operation::Write {
            pane: pane.id,
            bytes: bytes.to_vec(),
        })];
    }
    Vec::new()
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    let before = focus_capable_active_pane(state);
    let mut actions = update_inner(state, msg, cx);
    let after = focus_capable_active_pane(state);
    actions.extend(focus_transition_actions(state, before, after));
    actions
}

fn update_inner(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(cmd) => return command(state, &cmd, cx),
        Msg::Layout(area) => {
            return sync_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);
        }
        Msg::RestoreTabSplits(restored_splits) => {
            for tab in &mut state.tabs {
                for pane in &mut tab.panes {
                    pane.defer_layout = false;
                }
            }
            for restored in restored_splits {
                let Some(tab) = state.tabs.get_mut(restored.tab) else {
                    continue;
                };
                let mut seen = vec![false; tab.panes.len()];
                if restored_split_leaf_count(&restored.split) != tab.panes.len()
                    || !validate_restored_split(&restored.split, tab.panes.len(), &mut seen)
                {
                    continue;
                }
                if let Some(splits) = decode_restored_split(&restored.split, &tab.panes) {
                    tab.splits = splits;
                }
            }
            return sync_all_layouts(
                state,
                cx.layout.terminal,
                cx.layout.terminal_dock,
                cx.layout.chat_shown,
            );
        }
        Msg::RestoreShell(restored) => {
            let mux_identity = restored.mux_session.clone().zip(restored.mux_pane.clone());
            if restored.new_tab && !state.tabs.is_empty() {
                state.open = true;
                state.add_tab(cx, PaneKind::Shell);
                if let Some(pane) = state.active() {
                    pane.host = restored.host.clone();
                    pane.connection = if pane.host.is_some() {
                        PaneConnection::Connecting
                    } else {
                        PaneConnection::Local
                    };
                    pane.mux_session = mux_identity.as_ref().map(|(session, _)| session.clone());
                    pane.mux_pane = mux_identity.as_ref().map(|(_, pane)| pane.clone());
                    pane.label = restored.label.clone();
                }
            } else {
                open_shell_pane(
                    state,
                    cx,
                    restored.host.clone(),
                    Vec::new(),
                    restored.label.clone(),
                    Vec::new(),
                    mux_identity,
                );
            }
            if restored.tab_zoomed
                && let Some(tab) = state.tabs.get_mut(state.tab)
            {
                tab.zoomed = true;
            }
            if let Some(pane) = state.active() {
                pane.manual_label = restored.manual_label;
                pane.defer_layout = restored.defer_layout;
                pane.restore_scrollback_offset =
                    (restored.scrollback_offset > 0).then_some(ScrollbackViewportRestore {
                        offset: restored.scrollback_offset,
                        scrollback_rows: (restored.scrollback_rows > 0)
                            .then_some(restored.scrollback_rows),
                        scrollback_generation: (restored.scrollback_generation > 0)
                            .then_some(restored.scrollback_generation),
                        anchor: restored.scrollback_anchor.clone(),
                    });
                if let Some(cwd) = restored.cwd {
                    pane.cwd = Some(cwd);
                }
            }
            let mut actions = vec![Action::Focus(Focus::Terminal)];
            if !restored.defer_layout {
                actions.extend(sync_layout(
                    state,
                    cx.layout.terminal,
                    cx.layout.terminal_dock,
                    cx.layout.chat_shown,
                ));
            }
            return actions;
        }
        Msg::Picked { tag, value } if tag == "rename" => {
            if let Some(pane) = state.active() {
                let trimmed = value.trim();
                pane.manual_label = !trimmed.is_empty();
                pane.label = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
        }
        Msg::Picked { tag, value } if tag == "rename-tab" => {
            if let Some(tab) = state.tabs.get_mut(state.tab) {
                let trimmed = value.trim();
                tab.name = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            }
        }
        Msg::Picked { tag, value } if tag == "search" => {
            let query = value.trim();
            let found = state.active().and_then(|pane| {
                pane.search_query = (!query.is_empty()).then(|| query.to_owned());
                let found = pane
                    .parser
                    .as_mut()
                    .and_then(|parser| search_scrollback_before(parser, query, None));
                pane.search_match = found;
                found
            });
            return vec![search_result_action(found.is_some(), false)];
        }
        Msg::Picked { tag, value } if tag == "grid" => {
            return command(state, &Command::with_arg("terminal.grid", value), cx);
        }
        Msg::Picked { tag, value } if tag == "remote-attach" => {
            return command(state, &Command::with_arg("terminal.attach", value), cx);
        }
        Msg::Picked { .. } => {}
        Msg::Run { cwd, command } => {
            state.open = true;
            let mut pane = state.pane(cx, PaneKind::Shell);
            if let Some(dir) = cwd {
                pane.cwd = Some(dir);
            }
            pane.label = command.split_whitespace().next().map(str::to_owned);
            pane.pending_input = vec![command];
            state.tab = state.tabs.len();
            state.tabs.push(Tab {
                name: None,
                splits: Splits::Pane(pane.id),
                panes: vec![pane],
                active: 0,
                zoomed: false,
                orchestrator: None,
            });
            let mut actions = sync_layout(
                state,
                cx.layout.terminal,
                cx.layout.terminal_dock,
                cx.layout.chat_shown,
            );
            actions.push(Action::Focus(Focus::Terminal));
            return actions;
        }
        Msg::Output { pane, bytes, len } => {
            if state
                .hovered_link
                .as_ref()
                .is_some_and(|link| link.pane == pane)
            {
                state.hovered_link = None;
            }
            let active = state
                .tabs
                .get(state.tab)
                .and_then(|tab| tab.panes.get(tab.active))
                .is_some_and(|active| active.id == pane);
            let window_focused = state.window_focused;
            let surface_focused = state.surface_focused;
            let is_focused = active && window_focused && surface_focused;
            if let Some(target_pane) = state.by_id(pane)
                && let Some(parser) = target_pane.parser.as_mut()
            {
                let was_focus_reporting = parser.screen().focus_reporting();
                let consumed = len.min(bytes.len());
                parser.process(&bytes[..consumed]);
                let focus_reporting = parser.screen().focus_reporting();
                let replies = std::mem::take(&mut parser.callbacks_mut().bytes);
                let osc_updates = std::mem::take(&mut parser.callbacks_mut().osc7501);
                let window_title = parser
                    .callbacks()
                    .title
                    .as_deref()
                    .and_then(|raw| std::str::from_utf8(raw).ok())
                    .map(str::to_owned);
                for update in osc_updates {
                    match target_pane.agent.as_mut() {
                        Some(existing) => existing.apply_osc(update, is_focused),
                        None => {
                            target_pane.agent = Some(agent::PaneAgent::from_osc(update, is_focused))
                        }
                    }
                }
                let has_osc_agent = target_pane.agent.as_ref().is_some_and(|a| a.from_osc);
                if !has_osc_agent {
                    let now = Instant::now();
                    let due = target_pane
                        .last_agent_scan
                        .is_none_or(|t| now.duration_since(t).as_millis() >= 120);
                    if due {
                        target_pane.last_agent_scan = Some(now);
                        let label = target_pane.label.clone();
                        let screen = target_pane.parser.as_ref().map(|p| p.screen());
                        agent::refresh_detected_agent(
                            &mut target_pane.agent,
                            label.as_deref(),
                            window_title.as_deref(),
                            screen,
                            is_focused,
                        );
                    }
                }
                let mut actions = vec![effect(Operation::Acknowledge { pane, bytes })];
                if !replies.is_empty() {
                    actions.push(effect(Operation::Write {
                        pane,
                        bytes: replies,
                    }));
                }
                if !was_focus_reporting && focus_reporting {
                    actions.push(effect(Operation::Write {
                        pane,
                        bytes: if is_focused {
                            b"\x1b[I".to_vec()
                        } else {
                            b"\x1b[O".to_vec()
                        },
                    }));
                }
                return actions;
            }
        }
        Msg::Resync {
            pane,
            bytes,
            scrollback_complete,
        } => {
            if let Some(pane) = state.by_id(pane) {
                let (rows, cols) = pane
                    .parser
                    .as_ref()
                    .map(|parser| parser.screen().size())
                    .unwrap_or((24, 80));
                let mut parser = if scrollback_complete {
                    vt100::Parser::new_with_callbacks(
                        rows,
                        cols,
                        pane.scrollback,
                        Replies::default(),
                    )
                } else {
                    replacement_parser_preserving_scrollback(
                        pane.parser.as_mut(),
                        rows,
                        cols,
                        pane.scrollback,
                    )
                };
                parser.process(&bytes);
                pane.scrollback_replay_complete = scrollback_complete;
                pane.parser = Some(parser);
            }
        }
        Msg::ResyncStart {
            pane,
            scrollback_complete,
        } => {
            if let Some(pane) = state.by_id(pane) {
                let (rows, cols) = pane
                    .parser
                    .as_ref()
                    .map(|parser| parser.screen().size())
                    .unwrap_or((24, 80));
                pane.parser = Some(if scrollback_complete {
                    vt100::Parser::new_with_callbacks(
                        rows,
                        cols,
                        pane.scrollback,
                        Replies::default(),
                    )
                } else {
                    replacement_parser_preserving_scrollback(
                        pane.parser.as_mut(),
                        rows,
                        cols,
                        pane.scrollback,
                    )
                });
                pane.scrollback_replay_complete = scrollback_complete;
            }
        }
        Msg::ScrollbackGeneration { pane, generation } => {
            if let Some(parser) = state.by_id(pane).and_then(|pane| pane.parser.as_mut()) {
                parser.screen_mut().set_scrollback_generation(generation);
                parser.callbacks_mut().scrollback_generation_tracked = true;
            }
        }
        Msg::Connection { pane, connection } => {
            let active = state
                .tabs
                .get(state.tab)
                .and_then(|tab| tab.panes.get(tab.active))
                .is_some_and(|active| active.id == pane);
            if let Some(pane) = state.by_id(pane) {
                pane.connection = connection;
                if matches!(connection, PaneConnection::Live) {
                    let mut focus_reporting = false;
                    if let Some(restore) = pane.restore_scrollback_offset.take()
                        && let Some(parser) = pane.parser.as_mut()
                    {
                        let disconnected_rows = restore
                            .scrollback_rows
                            .map(|rows| parser.screen().scrollback_rows().saturating_sub(rows))
                            .unwrap_or(0);
                        let generation_offset = restore.scrollback_generation.and_then(|saved| {
                            let current = parser.screen().scrollback_generation();
                            let saturated = parser.screen().scrollback_rows()
                                >= parser.screen().scrollback_capacity();
                            if current < saved
                                || (saturated && !parser.callbacks().scrollback_generation_tracked)
                            {
                                return None;
                            }
                            let archived = usize::try_from(current - saved).unwrap_or(usize::MAX);
                            Some(restore.offset.saturating_add(archived))
                        });
                        let generation_offset = generation_offset.and_then(|offset| {
                            if offset > parser.screen().scrollback_rows() {
                                // The anchored row has already been evicted. Clamp to the
                                // oldest retained row instead of scanning for an anchor that
                                // can no longer exist.
                                return Some(offset);
                            }
                            viewport_anchor_matches_at_offset(
                                parser.screen_mut(),
                                offset,
                                &restore.anchor,
                            )
                            .then_some(offset)
                        });
                        let offset = generation_offset
                            .or_else(|| {
                                anchored_scrollback_offset(parser.screen(), &restore.anchor)
                            })
                            .unwrap_or(restore.offset + disconnected_rows);
                        parser.screen_mut().set_scrollback(offset);
                        focus_reporting = parser.screen().focus_reporting();
                    } else if let Some(parser) = pane.parser.as_ref() {
                        focus_reporting = parser.screen().focus_reporting();
                    }
                    if active && focus_reporting {
                        return vec![effect(Operation::Write {
                            pane: pane.id,
                            bytes: if effective_terminal_focus(state) {
                                b"\x1b[I".to_vec()
                            } else {
                                b"\x1b[O".to_vec()
                            },
                        })];
                    }
                } else {
                    if matches!(
                        connection,
                        PaneConnection::Reconnecting | PaneConnection::Syncing
                    ) && pane.restore_scrollback_offset.is_none()
                    {
                        pane.restore_scrollback_offset = pane
                            .parser
                            .as_ref()
                            .map(|parser| ScrollbackViewportRestore {
                                offset: parser.screen().scrollback(),
                                scrollback_rows: pane
                                    .scrollback_replay_complete
                                    .then(|| parser.screen().scrollback_rows()),
                                scrollback_generation: Some(
                                    parser.screen().scrollback_generation(),
                                ),
                                anchor: viewport_anchor(parser.screen()),
                            })
                            .filter(|restore| restore.offset > 0);
                    }
                    pane.latency_ms = None;
                }
            }
        }
        Msg::Latency { pane, latency_ms } => {
            if let Some(pane) = state.by_id(pane) {
                pane.latency_ms = Some(latency_ms);
            }
        }
        Msg::Label { pane, label } => {
            if let Some(pane) = state.by_id(pane)
                && !pane.manual_label
                && !label.trim().is_empty()
            {
                pane.label = Some(label);
            }
        }
        Msg::Host { pane, host } => {
            if let Some(pane) = state.by_id(pane)
                && !host.trim().is_empty()
            {
                pane.host = Some(host);
            }
        }
        Msg::HostResolved { pane, host } => {
            if let Some(pane) = state.by_id(pane) {
                pane.host = host;
                if pane.host.is_none() {
                    pane.connection = PaneConnection::Local;
                }
            }
        }
        Msg::MuxIdentity {
            pane,
            session,
            mux_pane,
        } => {
            if let Some(pane) = state.by_id(pane) {
                pane.mux_session = Some(session);
                pane.mux_pane = Some(mux_pane);
            }
        }
        Msg::RemoteSessions(sessions) => {
            state.remote_sessions = sessions;
        }
        Msg::RemoteMachines(machines) => {
            state.remote_machines = machines;
        }
        Msg::Exited(pane, status) => {
            if state.popup.as_ref().is_some_and(|p| p.id == pane) {
                state.popup = None;
                return Vec::new();
            }
            let visible = state.open
                && state
                    .tabs
                    .get(state.tab)
                    .and_then(|tab| tab.panes.get(tab.active))
                    .is_some_and(|active| active.id == pane);
            if let Some(pane) = state.by_id(pane) {
                pane.ended = true;
                if !visible {
                    let label = pane
                        .label
                        .clone()
                        .unwrap_or_else(|| format!("Shell {}", pane.id.number()));
                    let detail = status.map_or_else(
                        || "exited".into(),
                        |code| format!("exited with status {code}"),
                    );
                    return vec![Action::Notify(Notice {
                        level: if status == Some(0) {
                            NoticeLevel::Success
                        } else {
                            NoticeLevel::Warning
                        },
                        text: format!("{label} {detail}."),
                    })];
                }
            }
        }
        Msg::Drained(_) => {}
        Msg::Bind { pane, session } => {
            if let Some(pane) = state.by_id(pane) {
                pane.session = session;
            }
        }
        Msg::Activate(id) => {
            if let Some((index, tab)) = state
                .tabs
                .iter_mut()
                .enumerate()
                .find(|(_, tab)| tab.panes.iter().any(|pane| pane.id == id))
                && let Some(active) = tab.panes.iter().position(|pane| pane.id == id)
            {
                tab.active = active;
                state.tab = index;
            }
        }
        Msg::Key(key) => {
            // 1. Floating popup scratch terminal
            if state.popup.is_some() {
                if modes::is_prefix_key(key) {
                    state.mode = modes::TerminalMode::Prefix;
                    return Vec::new();
                }
                if state.mode == modes::TerminalMode::Prefix {
                    state.mode = modes::TerminalMode::Normal;
                    if matches!(
                        key.code,
                        KeyCode::Char('t') | KeyCode::Char('q') | KeyCode::Esc
                    ) {
                        return toggle_popup(state, cx);
                    }
                }
                if let Some(popup) = state.popup.as_mut() {
                    if popup.ended && matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                        let id = popup.id;
                        state.popup = None;
                        return vec![effect(Operation::Close(id))];
                    }
                    if !popup.ended
                        && let Some(parser) = &mut popup.parser
                        && let Some(bytes) = key_bytes(key, parser.screen().application_cursor())
                    {
                        parser.screen_mut().set_scrollback(0);
                        return vec![effect(Operation::Write {
                            pane: popup.id,
                            bytes,
                        })];
                    }
                }
                return Vec::new();
            }

            // 2. Context menu overlay
            if let Some(menu) = state.context_menu.as_mut() {
                if let Some(outcome) = menu.handle_key(key) {
                    state.context_menu = None;
                    if let Some(action) = outcome {
                        return execute_context_action(state, action, cx);
                    }
                }
                return Vec::new();
            }

            // 3. Go To picker overlay (prefix+g)
            if state.goto.is_some() {
                let entries = build_goto_entries(state);
                if let Some(goto) = state.goto.as_mut()
                    && let Some(outcome) = goto.handle_key(key, &entries)
                {
                    state.goto = None;
                    if let Some(target) = outcome {
                        return activate_goto_target(state, target, cx);
                    }
                }
                return Vec::new();
            }

            // 4. Machines & remote connections modal (prefix+m)
            if let Some(modal) = state.machines_modal.as_mut() {
                if let Some(outcome) = modal.handle_key(key, &state.remote_machines) {
                    return handle_machines_outcome(state, outcome, cx);
                }
                return Vec::new();
            }

            // 5. Modal terminal modes (Prefix / Resize / Copy / Navigate)
            match &mut state.mode {
                modes::TerminalMode::Prefix => {
                    let action = modes::decode_prefix_key(key);
                    state.mode = modes::TerminalMode::Normal;
                    return execute_prefix_action(state, action, cx);
                }
                modes::TerminalMode::Resize => {
                    let dir = match key.code {
                        KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                            state.mode = modes::TerminalMode::Normal;
                            return Vec::new();
                        }
                        KeyCode::Char('h') | KeyCode::Left => Some(Direction::Left),
                        KeyCode::Char('l') | KeyCode::Right => Some(Direction::Right),
                        KeyCode::Char('k') | KeyCode::Up => Some(Direction::Up),
                        KeyCode::Char('j') | KeyCode::Down => Some(Direction::Down),
                        _ => None,
                    };
                    if let Some(direction) = dir
                        && let Some(tab) = state.tabs.get_mut(state.tab)
                    {
                        let active = tab.panes[tab.active].id;
                        if tab.splits.nudge_pane(active, direction, 2) {
                            return sync_layout(
                                state,
                                cx.layout.terminal,
                                cx.layout.terminal_dock,
                                cx.layout.chat_shown,
                            );
                        }
                    }
                    return Vec::new();
                }
                modes::TerminalMode::Copy(copy) => {
                    let mut copy_state = copy.clone();
                    let outcome = state.active().and_then(|pane| {
                        pane.parser.as_mut().map(|parser| {
                            modes::handle_copy_key(&mut copy_state, key, parser.screen_mut())
                        })
                    });
                    match outcome {
                        Some(modes::CopyOutcome::Continue) => {
                            state.mode = modes::TerminalMode::Copy(copy_state);
                        }
                        Some(modes::CopyOutcome::Exit) | None => {
                            state.mode = modes::TerminalMode::Normal;
                        }
                        Some(modes::CopyOutcome::Yank(text)) => {
                            state.mode = modes::TerminalMode::Normal;
                            if !text.is_empty() {
                                return vec![
                                    Action::Effect(Effect::CopyText(text)),
                                    Action::Notify(Notice {
                                        level: NoticeLevel::Success,
                                        text: "Copied selection to clipboard.".into(),
                                    }),
                                ];
                            }
                        }
                        Some(modes::CopyOutcome::Search(query)) => {
                            state.mode = modes::TerminalMode::Copy(copy_state);
                            let found = state.active().and_then(|pane| {
                                pane.search_query = Some(query.clone());
                                let hit = pane.parser.as_mut().and_then(|p| {
                                    search_scrollback_before(p, &query, pane.search_match)
                                });
                                pane.search_match = hit;
                                hit
                            });
                            return vec![search_result_action(found.is_some(), false)];
                        }
                    }
                    return Vec::new();
                }
                modes::TerminalMode::Navigate(nav) => {
                    let nav_actions = state.last_nav_actions.borrow().clone();
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') => {
                            state.mode = modes::TerminalMode::Normal;
                            return Vec::new();
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            if !nav_actions.is_empty() {
                                nav.cursor =
                                    (nav.cursor + nav_actions.len() - 1) % nav_actions.len();
                            }
                            return Vec::new();
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !nav_actions.is_empty() {
                                nav.cursor = (nav.cursor + 1) % nav_actions.len();
                            }
                            return Vec::new();
                        }
                        KeyCode::Enter => {
                            let hit = nav_actions.get(nav.cursor).cloned();
                            state.mode = modes::TerminalMode::Normal;
                            if let Some(hit) = hit {
                                return execute_rail_hit(state, hit, cx);
                            }
                            return Vec::new();
                        }
                        _ => return Vec::new(),
                    }
                }
                modes::TerminalMode::Normal => {
                    if modes::is_prefix_key(key) {
                        state.mode = modes::TerminalMode::Prefix;
                        return Vec::new();
                    }
                }
            }

            // 6. Normal terminal mode passthrough
            if let Some(actions) = fanout_input(
                state,
                |parser| key_bytes(key, parser.screen().application_cursor()),
                true,
            ) {
                return actions;
            }
            if key.code == KeyCode::Esc && state.mouse_selection.take().is_some() {
                return Vec::new();
            }
            if let Some(pane) = state.active()
                && !pane.ended
                && let Some(parser) = &mut pane.parser
                && let Some(bytes) = key_bytes(key, parser.screen().application_cursor())
            {
                parser.screen_mut().set_scrollback(0);
                return vec![effect(Operation::Write {
                    pane: pane.id,
                    bytes,
                })];
            }
        }
        Msg::Focus(focused) => {
            let before = effective_terminal_focus(state);
            state.window_focused = focused;
            let after = effective_terminal_focus(state);
            if before != after {
                return focus_reporting_input_actions(state, after);
            }
        }
        Msg::SurfaceFocus(focused) => {
            let before = effective_terminal_focus(state);
            state.surface_focused = focused;
            let after = effective_terminal_focus(state);
            if before != after {
                return focus_reporting_input_actions(state, after);
            }
        }
        Msg::Paste(text) => {
            let text = text.as_str();
            if let Some(actions) = fanout_input(
                state,
                |parser| {
                    Some(if parser.screen().bracketed_paste() {
                        format!("\x1b[200~{text}\x1b[201~").into_bytes()
                    } else {
                        text.as_bytes().to_vec()
                    })
                },
                true,
            ) {
                return actions;
            }
            if let Some(pane) = state.active()
                && !pane.ended
                && let Some(parser) = &mut pane.parser
            {
                let bytes = if parser.screen().bracketed_paste() {
                    format!("\x1b[200~{text}\x1b[201~").into_bytes()
                } else {
                    text.as_bytes().to_vec()
                };
                parser.screen_mut().set_scrollback(0);
                return vec![effect(Operation::Write {
                    pane: pane.id,
                    bytes,
                })];
            }
        }
        Msg::Mouse(mouse) => {
            // 1. Context menu captures mouse first
            if let Some(menu) = state.context_menu.as_mut() {
                if let Some(outcome) = menu.handle_mouse(mouse, cx.layout.area) {
                    state.context_menu = None;
                    if let Some(action) = outcome {
                        return execute_context_action(state, action, cx);
                    }
                }
                return Vec::new();
            }

            // 2. Mouse-native Go To, Machines modal, and Popup scratch terminal
            if state.goto.is_some() {
                let entries = build_goto_entries(state);
                if let Some(goto) = state.goto.as_mut()
                    && let Some(outcome) = goto.handle_mouse(mouse, cx.layout.area, &entries)
                {
                    state.goto = None;
                    if let Some(target) = outcome {
                        return activate_goto_target(state, target, cx);
                    }
                }
                return Vec::new();
            }
            if let Some(modal) = state.machines_modal.as_mut() {
                if let Some(outcome) =
                    modal.handle_mouse(mouse, cx.layout.area, &state.remote_machines)
                {
                    return handle_machines_outcome(state, outcome, cx);
                }
                return Vec::new();
            }
            if let Some(popup) = state.popup.as_mut() {
                let popup_rect = overlays::popup_area(cx.layout.area);
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && !ui::contains(popup_rect, mouse.column, mouse.row)
                {
                    return toggle_popup(state, cx);
                }
                let inner = Rect::new(
                    popup_rect.x + 1,
                    popup_rect.y + 1,
                    popup_rect.width.saturating_sub(2),
                    popup_rect.height.saturating_sub(2),
                );
                if ui::contains(inner, mouse.column, mouse.row)
                    && let Some(parser) = popup.parser.as_mut()
                {
                    let mode = parser.screen().mouse_protocol_mode();
                    if mode != vt100::MouseProtocolMode::None {
                        let column = mouse.column - inner.x + 1;
                        let row = mouse.row - inner.y + 1;
                        if let Some(bytes) = encode_mouse_event(
                            mouse,
                            column,
                            row,
                            mode,
                            parser.screen().mouse_protocol_encoding(),
                        ) {
                            return vec![effect(Operation::Write {
                                pane: popup.id,
                                bytes,
                            })];
                        }
                    } else {
                        match mouse.kind {
                            MouseEventKind::ScrollUp => {
                                let offset = parser.screen().scrollback();
                                parser.screen_mut().set_scrollback(offset.saturating_add(3));
                            }
                            MouseEventKind::ScrollDown => {
                                let offset = parser.screen().scrollback();
                                parser.screen_mut().set_scrollback(offset.saturating_sub(3));
                            }
                            _ => {}
                        }
                    }
                }
                return Vec::new();
            }

            // 3. Active border / split drag
            if state.dragging || state.split_drag.is_some() {
                match mouse.kind {
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if state.dragging {
                            state.side_chat_width =
                                Some(mouse.column.saturating_sub(cx.layout.header.x));
                        } else if let Some(node) = state.split_drag
                            && let Some(area) = cx.layout.terminal
                        {
                            let surface = surface_layout(
                                state,
                                area,
                                cx.layout.terminal_dock,
                                cx.layout.chat_shown,
                            );
                            let resized = state.tabs.get_mut(state.tab).is_some_and(|tab| {
                                tab.splits.resize_in_content(
                                    surface.content,
                                    node,
                                    mouse.column,
                                    mouse.row,
                                )
                            });
                            if resized {
                                return sync_layout(
                                    state,
                                    cx.layout.terminal,
                                    cx.layout.terminal_dock,
                                    cx.layout.chat_shown,
                                );
                            }
                        }
                    }
                    MouseEventKind::Up(_) | MouseEventKind::Down(_) => {
                        if state.dragging {
                            state.dragging = false;
                            return vec![Action::Effect(Effect::SavePrefs)];
                        }
                        state.split_drag = None;
                    }
                    _ => {}
                }
                return Vec::new();
            }

            // 4. Active mouse text selection drag / release (auto-copy on release)
            if let Some(mut sel) = state.mouse_selection
                && sel.active
            {
                let Some(area) = cx.layout.terminal else {
                    state.mouse_selection = None;
                    return Vec::new();
                };
                let surface =
                    surface_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);
                let pane_rect = state.tabs.get(state.tab).and_then(|tab| {
                    let count = tab.panes.len();
                    terminal_regions_in_content(
                        surface.content,
                        &tab.splits,
                        tab.panes[tab.active].id,
                        tab.zoomed,
                    )
                    .panes
                    .into_iter()
                    .find(|(id, _)| *id == sel.pane)
                    .and_then(|(id, rect)| {
                        let pane = tab.panes.iter().find(|p| p.id == id)?;
                        Some(pane_content(pane.kind, count, tab.zoomed, rect))
                    })
                });
                match mouse.kind {
                    MouseEventKind::Drag(MouseButton::Left) => {
                        if let Some(content) = pane_rect
                            && !content.is_empty()
                        {
                            let col = mouse
                                .column
                                .clamp(content.x, content.right().saturating_sub(1))
                                - content.x;
                            let row = mouse
                                .row
                                .clamp(content.y, content.bottom().saturating_sub(1))
                                - content.y;
                            if sel.mode == selection::SelectionMode::Word
                                && let Some(screen) = state
                                    .by_id(sel.pane)
                                    .and_then(|p| p.parser.as_ref())
                                    .map(|p| p.screen())
                            {
                                let (ws, we) = selection::word_bounds_at(screen, row, col);
                                sel.head = if (row, col) < (sel.anchor.1, sel.anchor.0) {
                                    (ws, row)
                                } else {
                                    (we, row)
                                };
                            } else if sel.mode == selection::SelectionMode::Line {
                                let last_col = content.width.saturating_sub(1);
                                sel.head = if row < sel.anchor.1 {
                                    (0, row)
                                } else {
                                    (last_col, row)
                                };
                            } else {
                                sel.head = (col, row);
                            }
                            state.mouse_selection = Some(sel);
                        }
                        return Vec::new();
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        sel.active = false;
                        if sel.is_non_empty() {
                            let copied = state
                                .by_id(sel.pane)
                                .and_then(|p| p.parser.as_ref())
                                .map(|p| selection::extract_selected_text(p.screen(), &sel))
                                .unwrap_or_default();
                            state.mouse_selection = None;
                            if !copied.trim().is_empty() {
                                return vec![
                                    Action::Effect(Effect::CopyText(copied)),
                                    Action::Notify(Notice {
                                        level: NoticeLevel::Info,
                                        text: "Copied selection to clipboard.".into(),
                                    }),
                                ];
                            }
                        } else {
                            state.mouse_selection = None;
                        }
                        return Vec::new();
                    }
                    _ => {}
                }
            }

            // 5. Left border drag between Chat and Terminal
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && has_left_border(cx.layout.terminal_dock, cx.layout.chat_shown)
                && cx
                    .layout
                    .terminal
                    .is_some_and(|area| mouse.column == area.x)
            {
                state.dragging = true;
                return Vec::new();
            }

            let Some(area) = cx.layout.terminal else {
                return Vec::new();
            };
            let surface =
                surface_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);

            // 6. Left Agents + Machines rail clicks / right-clicks
            if let Some(rail_area) = surface.rail
                && ui::contains(rail_area, mouse.column, mouse.row)
            {
                let hits = state.last_rail_hits.borrow().clone();
                if mouse.kind == MouseEventKind::Down(MouseButton::Right) {
                    if let Some(hit) = hits
                        .iter()
                        .find(|h| ui::contains(h.rect, mouse.column, mouse.row))
                        && let Some(host) = &hit.host_context
                    {
                        state.context_menu = Some(overlays::ContextMenu::for_host(
                            mouse.column,
                            mouse.row,
                            host,
                        ));
                    }
                    return Vec::new();
                }
                if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                    && let Some(hit) = hits
                        .into_iter()
                        .find(|h| ui::contains(h.rect, mouse.column, mouse.row))
                {
                    return execute_rail_hit(state, hit.action, cx);
                }
                return Vec::new();
            }

            // 7. Tab bar clicks & right-click menu
            if ui::contains(surface.bar, mouse.column, mouse.row) {
                if mouse.kind == MouseEventKind::Down(MouseButton::Right) {
                    state.context_menu = Some(overlays::ContextMenu::for_tab(
                        mouse.column,
                        mouse.row,
                        state.tab_bar_bottom,
                    ));
                    return Vec::new();
                }
                if mouse.kind == MouseEventKind::Down(MouseButton::Middle) {
                    let tab_hits = state.last_tab_hits.borrow().clone();
                    if let Some((_, TabBarHit::SelectTab(index))) = tab_hits
                        .into_iter()
                        .find(|(rect, _)| ui::contains(*rect, mouse.column, mouse.row))
                        && let Some(tab) = state.tabs.get(index)
                    {
                        let ids: Vec<PaneId> = tab.panes.iter().map(|p| p.id).collect();
                        let mut actions = Vec::new();
                        for id in ids {
                            actions.extend(command(
                                state,
                                &Command::with_arg("terminal.close", id.0.to_string()),
                                cx,
                            ));
                        }
                        return actions;
                    }
                    return Vec::new();
                }
                if matches!(mouse.kind, MouseEventKind::ScrollUp) {
                    return vec![Action::Command(Command::new("terminal.prevTab"))];
                }
                if matches!(mouse.kind, MouseEventKind::ScrollDown) {
                    return vec![Action::Command(Command::new("terminal.nextTab"))];
                }
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    let hit = state
                        .last_tab_hits
                        .borrow()
                        .iter()
                        .find(|(rect, _)| ui::contains(*rect, mouse.column, mouse.row))
                        .map(|(_, hit)| *hit);
                    if let Some(hit) = hit {
                        return match hit {
                            TabBarHit::ToggleRail => {
                                vec![Action::Command(Command::new("terminal.toggleRail"))]
                            }
                            TabBarHit::SelectTab(index) => {
                                let now = Instant::now();
                                let is_double = state.last_tab_click.is_some_and(|(prev, at)| {
                                    prev == index && now.duration_since(at).as_millis() <= 400
                                });
                                state.last_tab_click = Some((index, now));
                                if is_double && index == state.tab {
                                    vec![Action::Command(Command::new("terminal.renameTab"))]
                                } else {
                                    vec![Action::Command(Command::with_arg(
                                        "terminal.selectTab",
                                        (index + 1).to_string(),
                                    ))]
                                }
                            }
                            TabBarHit::NewTab => {
                                vec![Action::Command(Command::new("terminal.newShell"))]
                            }
                            TabBarHit::ToggleZoom => {
                                vec![Action::Command(Command::new("terminal.zoom"))]
                            }
                            TabBarHit::ToggleSync => {
                                vec![Action::Command(Command::new("terminal.broadcast"))]
                            }
                            TabBarHit::OpenMachines => {
                                vec![Action::Command(Command::new("terminal.machines"))]
                            }
                            TabBarHit::ClosePanel => {
                                vec![Action::Command(Command::new("terminal.toggle"))]
                            }
                        };
                    }
                }
                return Vec::new();
            }

            // 8. Split divider drag
            if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                let hit = state.tabs.get(state.tab).and_then(|tab| {
                    terminal_regions_in_content(
                        surface.content,
                        &tab.splits,
                        tab.panes[tab.active].id,
                        tab.zoomed,
                    )
                    .dividers
                    .into_iter()
                    .find(|divider| ui::contains(divider.area, mouse.column, mouse.row))
                    .map(|divider| divider.node)
                });
                if let Some(node) = hit {
                    state.split_drag = Some(node);
                    return Vec::new();
                }
            }

            // 9. Pane hit: right-click menu, Ctrl+hover/click links, drag/double-click select, PTY mouse
            if let Some(tab) = state.tabs.get_mut(state.tab)
                && let Some((id, rect)) = terminal_regions_in_content(
                    surface.content,
                    &tab.splits,
                    tab.panes[tab.active].id,
                    tab.zoomed,
                )
                .panes
                .into_iter()
                .find(|(_, rect)| ui::contains(*rect, mouse.column, mouse.row))
                && let Some(index) = tab.panes.iter().position(|pane| pane.id == id)
            {
                if mouse.kind == MouseEventKind::Down(MouseButton::Right) {
                    tab.active = index;
                    let zoomed = tab.zoomed;
                    let broadcast = state.broadcast;
                    state.context_menu = Some(overlays::ContextMenu::for_pane(
                        mouse.column,
                        mouse.row,
                        id,
                        zoomed,
                        broadcast,
                    ));
                    return Vec::new();
                }
                if mouse.kind == MouseEventKind::Down(MouseButton::Middle)
                    && pane_has_header(tab.panes[index].kind, tab.panes.len(), tab.zoomed, rect)
                    && mouse.row == rect.y
                {
                    return vec![Action::Command(Command::with_arg(
                        "terminal.close",
                        id.0.to_string(),
                    ))];
                }
                let mut actions = Vec::new();
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    if pane_has_header(tab.panes[index].kind, tab.panes.len(), tab.zoomed, rect)
                        && pane_close_button(rect)
                            .is_some_and(|btn| ui::contains(btn, mouse.column, mouse.row))
                    {
                        return vec![Action::Command(Command::with_arg(
                            "terminal.close",
                            id.0.to_string(),
                        ))];
                    }
                    if let Some(agent) = tab.panes[index].agent.as_mut() {
                        agent.mark_seen();
                    }
                    actions.push(Action::Command(Command::with_arg(
                        "terminal.selectPane",
                        id.0.to_string(),
                    )));
                }
                let content =
                    pane_content(tab.panes[index].kind, tab.panes.len(), tab.zoomed, rect);
                if !ui::contains(content, mouse.column, mouse.row) {
                    state.hovered_link = None;
                    return actions;
                }

                let rel_col = mouse.column - content.x;
                let rel_row = mouse.row - content.y;
                let ctrl = mouse.modifiers.contains(KeyModifiers::CONTROL);

                // Ctrl+Hover underlines visible link segments; Ctrl+Click opens the URL!
                if ctrl {
                    if let Some(screen) = tab.panes[index].parser.as_ref().map(|p| p.screen()) {
                        let found = selection::link_at(screen, id, rel_col, rel_row);
                        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                            && let Some(link) = found.as_ref()
                        {
                            actions.push(Action::Effect(Effect::OpenUrl(link.url.clone())));
                            return actions;
                        }
                        state.hovered_link = found;
                    }
                    if matches!(mouse.kind, MouseEventKind::Moved) {
                        return actions;
                    }
                } else if matches!(mouse.kind, MouseEventKind::Moved) {
                    state.hovered_link = None;
                }

                if let Some(parser) = tab.panes[index].parser.as_mut() {
                    let mode = parser.screen().mouse_protocol_mode();
                    if mode != vt100::MouseProtocolMode::None {
                        let column = rel_col + 1;
                        let row = rel_row + 1;
                        if let Some(bytes) = encode_mouse_event(
                            mouse,
                            column,
                            row,
                            mode,
                            parser.screen().mouse_protocol_encoding(),
                        ) {
                            actions.push(effect(Operation::Write { pane: id, bytes }));
                        }
                        return actions;
                    }
                    if matches!(mouse.kind, MouseEventKind::Moved) {
                        return actions;
                    }
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) => {
                            let scrollback = parser.screen().scrollback();
                            if scrollback > 0
                                && scrollback_pill_rect(content, scrollback)
                                    .is_some_and(|r| ui::contains(r, mouse.column, mouse.row))
                            {
                                parser.screen_mut().set_scrollback(0);
                                return actions;
                            }
                            let now = Instant::now();
                            let count = state
                                .last_click
                                .map_or(1, |lc| lc.next_count(id, rel_col, rel_row, now));
                            state.last_click = Some(selection::LastClick {
                                pane: id,
                                col: rel_col,
                                row: rel_row,
                                count,
                                at: now,
                            });
                            if count == 3 {
                                let last_col = content.width.saturating_sub(1);
                                state.mouse_selection = Some(selection::MouseSelection {
                                    pane: id,
                                    anchor: (0, rel_row),
                                    head: (last_col, rel_row),
                                    mode: selection::SelectionMode::Line,
                                    active: true,
                                });
                            } else if count == 2 {
                                let (ws, we) =
                                    selection::word_bounds_at(parser.screen(), rel_row, rel_col);
                                state.mouse_selection = Some(selection::MouseSelection {
                                    pane: id,
                                    anchor: (ws, rel_row),
                                    head: (we, rel_row),
                                    mode: selection::SelectionMode::Word,
                                    active: true,
                                });
                            } else {
                                state.mouse_selection = Some(selection::MouseSelection {
                                    pane: id,
                                    anchor: (rel_col, rel_row),
                                    head: (rel_col, rel_row),
                                    mode: selection::SelectionMode::Char,
                                    active: true,
                                });
                            }
                        }
                        MouseEventKind::ScrollUp => {
                            let screen = parser.screen_mut();
                            let offset = screen.scrollback();
                            screen.set_scrollback(offset.saturating_add(3));
                        }
                        MouseEventKind::ScrollDown => {
                            let screen = parser.screen_mut();
                            let offset = screen.scrollback();
                            screen.set_scrollback(offset.saturating_sub(3));
                        }
                        _ => {}
                    }
                }
                return actions;
            }
        }
    }
    Vec::new()
}

fn mouse_button_bits(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

fn push_mouse_encoding_value(
    bytes: &mut Vec<u8>,
    value: u16,
    encoding: vt100::MouseProtocolEncoding,
) {
    let value = u32::from(value) + 32;
    if encoding == vt100::MouseProtocolEncoding::Default {
        bytes.push(value as u8);
    } else if let Some(ch) = char::from_u32(value) {
        let mut encoded = [0; 4];
        bytes.extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
    }
}

fn encode_mouse_event(
    mouse: MouseEvent,
    column: u16,
    row: u16,
    mode: vt100::MouseProtocolMode,
    encoding: vt100::MouseProtocolEncoding,
) -> Option<Vec<u8>> {
    let (base, press, release, drag, moved, scroll) = match mouse.kind {
        MouseEventKind::Down(button) => {
            (mouse_button_bits(button), true, false, false, false, false)
        }
        MouseEventKind::Up(button) => (mouse_button_bits(button), false, true, false, false, false),
        MouseEventKind::Drag(button) => (
            32 + mouse_button_bits(button),
            false,
            false,
            true,
            false,
            false,
        ),
        MouseEventKind::Moved => (35, false, false, false, true, false),
        MouseEventKind::ScrollUp => (64, false, false, false, false, true),
        MouseEventKind::ScrollDown => (65, false, false, false, false, true),
        MouseEventKind::ScrollLeft => (66, false, false, false, false, true),
        MouseEventKind::ScrollRight => (67, false, false, false, false, true),
    };
    let report = match mode {
        vt100::MouseProtocolMode::None => false,
        vt100::MouseProtocolMode::Press => press || scroll,
        vt100::MouseProtocolMode::PressRelease => press || release || scroll,
        vt100::MouseProtocolMode::ButtonMotion => press || release || drag || scroll,
        vt100::MouseProtocolMode::AnyMotion => press || release || drag || moved || scroll,
    };
    if !report {
        return None;
    }

    let mut code = base;
    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
        code += 4;
    }
    if mouse.modifiers.contains(KeyModifiers::ALT) {
        code += 8;
    }
    if mouse.modifiers.contains(KeyModifiers::CONTROL) {
        code += 16;
    }
    if encoding == vt100::MouseProtocolEncoding::Sgr {
        return Some(
            format!(
                "\x1b[<{code};{column};{row}{}",
                if release { 'm' } else { 'M' }
            )
            .into_bytes(),
        );
    }

    if release {
        code = 3;
        if mouse.modifiers.contains(KeyModifiers::SHIFT) {
            code += 4;
        }
        if mouse.modifiers.contains(KeyModifiers::ALT) {
            code += 8;
        }
        if mouse.modifiers.contains(KeyModifiers::CONTROL) {
            code += 16;
        }
    }
    if encoding == vt100::MouseProtocolEncoding::Default
        && (column > 223 || row > 223 || code > 223)
    {
        return None;
    }
    let mut bytes = b"\x1b[M".to_vec();
    push_mouse_encoding_value(&mut bytes, u16::from(code), encoding);
    push_mouse_encoding_value(&mut bytes, column, encoding);
    push_mouse_encoding_value(&mut bytes, row, encoding);
    Some(bytes)
}

fn key_bytes(key: KeyEvent, application_cursor: bool) -> Option<Vec<u8>> {
    let cursor = |c| format!("\x1b{}{c}", if application_cursor { 'O' } else { '[' });
    let text = match key.code {
        KeyCode::Enter => "\r".into(),
        KeyCode::Backspace => "\x7f".into(),
        KeyCode::Tab => "\t".into(),
        KeyCode::BackTab => "\x1b[Z".into(),
        KeyCode::Esc => "\x1b".into(),
        KeyCode::Up => cursor('A'),
        KeyCode::Down => cursor('B'),
        KeyCode::Right => cursor('C'),
        KeyCode::Left => cursor('D'),
        KeyCode::Home => cursor('H'),
        KeyCode::End => cursor('F'),
        KeyCode::Insert => "\x1b[2~".into(),
        KeyCode::Delete => "\x1b[3~".into(),
        KeyCode::PageUp => "\x1b[5~".into(),
        KeyCode::PageDown => "\x1b[6~".into(),
        KeyCode::F(n @ 1..=4) => format!("\x1bO{}", char::from(b'P' + n - 1)),
        KeyCode::F(n @ 5..=12) => {
            let code = [15, 17, 18, 19, 20, 21, 23, 24][usize::from(n - 5)];
            format!("\x1b[{code}~")
        }
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => {
            match c.to_ascii_uppercase() {
                c @ ('@'..='_') => char::from(c as u8 & 0x1f).to_string(),
                ' ' => "\0".into(),
                '?' => "\x7f".into(),
                _ => return None,
            }
        }
        KeyCode::Char(c) => c.to_string(),
        _ => return None,
    };
    let mut bytes = Vec::with_capacity(text.len() + 1);
    if key.modifiers.contains(KeyModifiers::ALT) {
        bytes.push(0x1b);
    }
    bytes.extend_from_slice(text.as_bytes());
    Some(bytes)
}

#[allow(dead_code)]
fn panel_close_button(area: Rect) -> Option<Rect> {
    (area.height > 0 && area.width >= 6).then(|| Rect::new(area.right() - 3, area.y, 3, 1))
}

fn pane_close_button(rect: Rect) -> Option<Rect> {
    (rect.height > 0 && rect.width >= 8).then(|| Rect::new(rect.right() - 3, rect.y, 3, 1))
}

fn clean_shell_title(title: &str, cwd: Option<&std::path::Path>) -> String {
    let trimmed = title.trim();
    let lower = trimmed.to_ascii_lowercase().replace('/', "\\");
    let is_windows_shell_path = (lower.contains("\\windows\\system32\\")
        || lower.contains("\\windows\\syswow64\\")
        || lower.contains("\\powershell\\"))
        && lower.ends_with(".exe");
    if is_windows_shell_path {
        let stem = trimmed
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(trimmed)
            .strip_suffix(".exe")
            .or_else(|| {
                trimmed
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(trimmed)
                    .strip_suffix(".EXE")
            })
            .unwrap_or("shell");
        if let Some(folder) = cwd
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
        {
            return format!("{stem} · {folder}");
        }
        return stem.to_owned();
    }
    trimmed.to_owned()
}

fn pane_name(pane: &Pane, cx: &ViewCx) -> String {
    match pane.kind {
        PaneKind::Shell => {
            let parser_title = pane
                .parser
                .as_ref()
                .and_then(|parser| parser.callbacks().title.as_deref())
                .and_then(|title| {
                    let title = String::from_utf8_lossy(title).trim().to_owned();
                    (!title.is_empty()).then(|| clean_shell_title(&title, pane.cwd.as_deref()))
                });
            if pane.manual_label {
                pane.label.clone()
            } else {
                parser_title.or_else(|| {
                    pane.label
                        .as_deref()
                        .map(|label| clean_shell_title(label, pane.cwd.as_deref()))
                })
            }
            .unwrap_or_else(|| format!("Shell {}", pane.id.0))
        }
        PaneKind::Chat => {
            let session = pane.session.and_then(|id| cx.model.session(id));
            let title = session.map_or_else(|| "New chat".to_owned(), |s| s.title.clone());
            let model = session.and_then(|s| {
                cx.model
                    .configs
                    .get(&s.id)
                    .and_then(|config| config.model.as_deref())
            });
            let account = session.and_then(|s| cx.model.account(s.account));
            match (model, account) {
                (Some(model), Some(account)) => {
                    format!("{title} · {model} · {}", account.display_name())
                }
                (Some(model), None) => format!("{title} · {model}"),
                (None, Some(account)) => format!("{title} · {}", account.display_name()),
                (None, None) => title,
            }
        }
    }
}

fn terminal_color(color: vt100::Color) -> ratatui::style::Color {
    match color {
        vt100::Color::Default => ratatui::style::Color::Reset,
        vt100::Color::Idx(index) => ratatui::style::Color::Indexed(index),
        vt100::Color::Rgb(red, green, blue) => ratatui::style::Color::Rgb(red, green, blue),
    }
}

fn toggle_popup(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    if let Some(popup) = state.popup.take() {
        return vec![effect(Operation::Close(popup.id))];
    }
    let bounds = cx.layout.area;
    let rect = overlays::popup_area(bounds);
    let rows = rect.height.saturating_sub(2).max(1);
    let cols = rect.width.saturating_sub(2).max(1);
    let mut pane = state.pane(cx, PaneKind::Shell);
    pane.label = Some("Popup".into());
    pane.parser = Some(vt100::Parser::new_with_callbacks(
        rows,
        cols,
        pane.scrollback,
        Replies::default(),
    ));
    let id = pane.id;
    let cwd = pane.cwd.clone();
    let scrollback = pane.scrollback;
    state.popup = Some(pane);
    state.mode = modes::TerminalMode::Normal;
    vec![
        Action::Focus(Focus::Terminal),
        effect(Operation::Spawn {
            pane: id,
            cwd,
            host: None,
            requirements: Vec::new(),
            mux_session: None,
            mux_pane: None,
            rows,
            cols,
            scrollback,
        }),
    ]
}

fn tab_display_name(tab: &Tab, index: usize) -> String {
    tab.name
        .clone()
        .unwrap_or_else(|| format!("Tab {}", index + 1))
}

fn pane_short_label(pane: &Pane) -> String {
    if let Some(label) = pane.label.as_deref()
        && !label.trim().is_empty()
    {
        return label.to_owned();
    }
    if let Some(title) = pane
        .parser
        .as_ref()
        .and_then(|p| p.callbacks().title.as_deref())
        .and_then(|raw| std::str::from_utf8(raw).ok())
    {
        let cleaned = agent::strip_leading_spinner(title);
        if !cleaned.is_empty() {
            return cleaned.to_owned();
        }
    }
    match pane.kind {
        PaneKind::Shell => format!("Shell {}", pane.id.number()),
        PaneKind::Chat => format!("Chat {}", pane.id.number()),
    }
}

fn build_goto_entries(state: &State) -> Vec<overlays::GotoEntry> {
    let mut entries = Vec::new();
    for (tab_idx, tab) in state.tabs.iter().enumerate() {
        let tab_label = tab_display_name(tab, tab_idx);
        for pane in &tab.panes {
            let machine = pane
                .host
                .as_deref()
                .map(|h| display_host(h).to_owned())
                .unwrap_or_else(|| "Local".to_owned());
            entries.push(overlays::GotoEntry {
                machine,
                tab_label: tab_label.clone(),
                pane_label: pane_short_label(pane),
                agent_name: pane.agent.as_ref().map(|a| a.display_name.clone()),
                state: pane.agent.as_ref().map(|a| a.state),
                cwd: pane.cwd.as_ref().map(|p| p.display().to_string()),
                target: overlays::GotoTarget::LocalPane {
                    tab: tab_idx,
                    pane: pane.id,
                },
            });
        }
    }
    for choice in &state.remote_sessions {
        if choice.pane.is_some() {
            continue;
        }
        entries.push(overlays::GotoEntry {
            machine: choice.host.clone(),
            tab_label: "remote mux".into(),
            pane_label: choice
                .label
                .clone()
                .unwrap_or_else(|| format!("session {}", short_id(&choice.session))),
            agent_name: None,
            state: None,
            cwd: Some(format!("{} pane(s)", choice.panes)),
            target: overlays::GotoTarget::RemoteSession {
                host: choice.host.clone(),
                session: choice.session.clone(),
            },
        });
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.state.map_or(0, |s| s.priority() + 1)));
    entries
}

fn activate_goto_target(
    state: &mut State,
    target: overlays::GotoTarget,
    cx: &UpdateCx,
) -> Vec<Action> {
    match target {
        overlays::GotoTarget::LocalPane { tab, pane } => {
            if let Some(tab_ref) = state.tabs.get_mut(tab)
                && let Some(idx) = tab_ref.panes.iter().position(|p| p.id == pane)
            {
                state.tab = tab;
                tab_ref.active = idx;
                if let Some(agent) = tab_ref.panes[idx].agent.as_mut() {
                    agent.mark_seen();
                }
                let mut actions = vec![Action::Focus(Focus::Terminal)];
                actions.extend(sync_layout(
                    state,
                    cx.layout.terminal,
                    cx.layout.terminal_dock,
                    cx.layout.chat_shown,
                ));
                return actions;
            }
            Vec::new()
        }
        overlays::GotoTarget::RemoteSession { host, session } => command(
            state,
            &Command::with_arg("terminal.attach", format!("{host} {session}")),
            cx,
        ),
    }
}

fn handle_machines_outcome(
    state: &mut State,
    outcome: overlays::MachinesOutcome,
    cx: &UpdateCx,
) -> Vec<Action> {
    match outcome {
        overlays::MachinesOutcome::Close => {
            state.machines_modal = None;
            Vec::new()
        }
        overlays::MachinesOutcome::SpawnLocal => {
            state.machines_modal = None;
            command(state, &Command::new("terminal.splitShell"), cx)
        }
        overlays::MachinesOutcome::SpawnOnHost(host) => {
            state.machines_modal = None;
            command(
                state,
                &Command::with_arg("terminal.spawn", format!("--node {host}")),
                cx,
            )
        }
        overlays::MachinesOutcome::Refresh => vec![
            Action::Effect(Effect::RefreshRemoteHosts),
            Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: "Refreshing remote machines…".into(),
            }),
        ],
        overlays::MachinesOutcome::AddHost {
            name,
            endpoint,
            tailscale,
        } => vec![Action::Effect(Effect::AddRemoteHost {
            name,
            endpoint,
            tailscale,
        })],
        overlays::MachinesOutcome::RemoveHost(name) => {
            vec![Action::Effect(Effect::RemoveRemoteHost(name))]
        }
    }
}

fn execute_context_action(
    state: &mut State,
    action: overlays::ContextAction,
    cx: &UpdateCx,
) -> Vec<Action> {
    match action {
        overlays::ContextAction::SplitRight => {
            command(state, &Command::new("terminal.splitShell"), cx)
        }
        overlays::ContextAction::SplitDown => {
            command(state, &Command::new("terminal.splitShellDown"), cx)
        }
        overlays::ContextAction::ZoomPane => command(state, &Command::new("terminal.zoom"), cx),
        overlays::ContextAction::CopyMode => command(state, &Command::new("terminal.copyMode"), cx),
        overlays::ContextAction::CopyVisible => command(state, &Command::new("terminal.copy"), cx),
        overlays::ContextAction::RenamePane => {
            command(state, &Command::new("terminal.renamePane"), cx)
        }
        overlays::ContextAction::ToggleBroadcast => {
            command(state, &Command::new("terminal.broadcast"), cx)
        }
        overlays::ContextAction::ClosePane(id) => command(
            state,
            &Command::with_arg("terminal.close", id.0.to_string()),
            cx,
        ),
        overlays::ContextAction::NewTab => command(state, &Command::new("terminal.newShell"), cx),
        overlays::ContextAction::RenameTab => {
            command(state, &Command::new("terminal.renameTab"), cx)
        }
        overlays::ContextAction::CloseTab => {
            if let Some(tab) = state.tabs.get(state.tab) {
                let ids: Vec<PaneId> = tab.panes.iter().map(|p| p.id).collect();
                let mut actions = Vec::new();
                for id in ids {
                    actions.extend(command(
                        state,
                        &Command::with_arg("terminal.close", id.0.to_string()),
                        cx,
                    ));
                }
                actions
            } else {
                Vec::new()
            }
        }
        overlays::ContextAction::OpenGoto => command(state, &Command::new("terminal.goto"), cx),
        overlays::ContextAction::OpenMachines => {
            command(state, &Command::new("terminal.machines"), cx)
        }
        overlays::ContextAction::TogglePopup => command(state, &Command::new("terminal.popup"), cx),
        overlays::ContextAction::ToggleTabBarPosition => {
            command(state, &Command::new("terminal.toggleTabBar"), cx)
        }
        overlays::ContextAction::SpawnOnHost(host) => command(
            state,
            &Command::with_arg("terminal.spawn", format!("--node {host}")),
            cx,
        ),
        overlays::ContextAction::AttachSession { host, session } => command(
            state,
            &Command::with_arg("terminal.attach", format!("{host} {session}")),
            cx,
        ),
        overlays::ContextAction::RefreshHosts => vec![Action::Effect(Effect::RefreshRemoteHosts)],
        overlays::ContextAction::RemoveHost(host) => {
            vec![Action::Effect(Effect::RemoveRemoteHost(host))]
        }
    }
}

fn execute_rail_hit(state: &mut State, hit: rail::RailHit, cx: &UpdateCx) -> Vec<Action> {
    match hit {
        rail::RailHit::ToggleRail => command(state, &Command::new("terminal.toggleRail"), cx),
        rail::RailHit::AddMachine => {
            state.machines_modal = Some(overlays::MachinesModal {
                selected: 0,
                adding: Some(overlays::AddMachineForm::default()),
            });
            Vec::new()
        }
        rail::RailHit::Agent { tab, pane } => {
            activate_goto_target(state, overlays::GotoTarget::LocalPane { tab, pane }, cx)
        }
        rail::RailHit::SelectTab(index) => command(
            state,
            &Command::with_arg("terminal.selectTab", (index + 1).to_string()),
            cx,
        ),
        rail::RailHit::ToggleMachineCollapse(name) => {
            if !state.collapsed_machines.remove(&name) {
                state.collapsed_machines.insert(name);
            }
            Vec::new()
        }
        rail::RailHit::MachineError { name, error } => vec![Action::Notify(Notice {
            level: NoticeLevel::Warning,
            text: format!("{name}: {error} — run `hyperlattice hosts status {name}` to verify"),
        })],
        rail::RailHit::SpawnLocal => command(state, &Command::new("terminal.splitShell"), cx),
        rail::RailHit::SpawnRemote(host) => command(
            state,
            &Command::with_arg("terminal.spawn", format!("--node {host}")),
            cx,
        ),
        rail::RailHit::AttachRemote { host, session } => command(
            state,
            &Command::with_arg("terminal.attach", format!("{host} {session}")),
            cx,
        ),
    }
}

fn execute_prefix_action(
    state: &mut State,
    action: modes::PrefixAction,
    cx: &UpdateCx,
) -> Vec<Action> {
    match action {
        modes::PrefixAction::SplitRight => command(state, &Command::new("terminal.splitShell"), cx),
        modes::PrefixAction::SplitDown => {
            command(state, &Command::new("terminal.splitShellDown"), cx)
        }
        modes::PrefixAction::NewTab => command(state, &Command::new("terminal.newShell"), cx),
        modes::PrefixAction::NextTab => command(state, &Command::new("terminal.nextTab"), cx),
        modes::PrefixAction::PrevTab => command(state, &Command::new("terminal.prevTab"), cx),
        modes::PrefixAction::SelectTab(n) => command(
            state,
            &Command::with_arg("terminal.selectTab", n.to_string()),
            cx,
        ),
        modes::PrefixAction::ClosePane => command(state, &Command::new("terminal.close"), cx),
        modes::PrefixAction::CloseTab => {
            execute_context_action(state, overlays::ContextAction::CloseTab, cx)
        }
        modes::PrefixAction::ZoomPane => command(state, &Command::new("terminal.zoom"), cx),
        modes::PrefixAction::Focus(dir) => {
            let cmd = match dir {
                Direction::Left => "terminal.focusLeft",
                Direction::Right => "terminal.focusRight",
                Direction::Up => "terminal.focusUp",
                Direction::Down => "terminal.focusDown",
            };
            command(state, &Command::new(cmd), cx)
        }
        modes::PrefixAction::Swap(dir) => {
            let cmd = match dir {
                Direction::Left => "terminal.swapLeft",
                Direction::Right => "terminal.swapRight",
                Direction::Up => "terminal.swapUp",
                Direction::Down => "terminal.swapDown",
            };
            command(state, &Command::new(cmd), cx)
        }
        modes::PrefixAction::ToggleRail => command(state, &Command::new("terminal.toggleRail"), cx),
        modes::PrefixAction::EnterResize => {
            state.mode = modes::TerminalMode::Resize;
            Vec::new()
        }
        modes::PrefixAction::EnterCopy => command(state, &Command::new("terminal.copyMode"), cx),
        modes::PrefixAction::EnterNavigate => {
            state.rail_open = true;
            state.mode = modes::TerminalMode::Navigate(modes::NavigateState::default());
            sync_layout(
                state,
                cx.layout.terminal,
                cx.layout.terminal_dock,
                cx.layout.chat_shown,
            )
        }
        modes::PrefixAction::OpenGoto => command(state, &Command::new("terminal.goto"), cx),
        modes::PrefixAction::OpenMachines => command(state, &Command::new("terminal.machines"), cx),
        modes::PrefixAction::TogglePopup => command(state, &Command::new("terminal.popup"), cx),
        modes::PrefixAction::RenamePane => command(state, &Command::new("terminal.renamePane"), cx),
        modes::PrefixAction::RenameTab => command(state, &Command::new("terminal.renameTab"), cx),
        modes::PrefixAction::ToggleBroadcast => {
            command(state, &Command::new("terminal.broadcast"), cx)
        }
        modes::PrefixAction::ToggleTabBarPosition => {
            command(state, &Command::new("terminal.toggleTabBar"), cx)
        }
        modes::PrefixAction::OpenHelp => vec![Action::Command(Command::new("help.open"))],
        modes::PrefixAction::Detach => command(state, &Command::new("terminal.toggle"), cx),
        modes::PrefixAction::SendPrefixByte => {
            if let Some(pane) = state.active()
                && !pane.ended
            {
                return vec![effect(Operation::Write {
                    pane: pane.id,
                    bytes: vec![0x02],
                })];
            }
            Vec::new()
        }
        modes::PrefixAction::Cancel => Vec::new(),
    }
}

fn build_rail_agents(state: &State) -> Vec<rail::RailAgentRow> {
    let active_id = state
        .tabs
        .get(state.tab)
        .and_then(|t| t.panes.get(t.active))
        .map(|p| p.id);
    let mut rows = Vec::new();
    for (tab_idx, tab) in state.tabs.iter().enumerate() {
        for pane in &tab.panes {
            let Some(agent) = &pane.agent else {
                continue;
            };
            rows.push(rail::RailAgentRow {
                tab: tab_idx,
                pane: pane.id,
                machine: pane
                    .host
                    .as_deref()
                    .map(|h| display_host(h).to_owned())
                    .unwrap_or_else(|| "Local".to_owned()),
                agent_name: agent.display_name.clone(),
                pane_label: pane_short_label(pane),
                state: agent.state,
                active: Some(pane.id) == active_id,
            });
        }
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.state.priority()));
    rows
}

fn build_rail_sessions(state: &State) -> Vec<rail::RailSessionRow> {
    state
        .remote_sessions
        .iter()
        .filter(|choice| choice.pane.is_none())
        .map(|choice| rail::RailSessionRow {
            host: choice.host.clone(),
            session: choice.session.clone(),
            label: choice
                .label
                .clone()
                .unwrap_or_else(|| short_id(&choice.session).to_owned()),
            panes: choice.panes,
            online: choice.online,
        })
        .collect()
}

struct ScreenOverlay<'a> {
    pane: PaneId,
    selection: Option<&'a selection::MouseSelection>,
    copy: Option<&'a modes::CopyState>,
    link: Option<&'a selection::HoveredLink>,
    theme: &'a crate::theme::Theme,
}

fn scrollback_pill_label(scrollback: usize) -> String {
    format!(" ↑ {scrollback} ")
}

fn scrollback_pill_rect(content: Rect, scrollback: usize) -> Option<Rect> {
    if scrollback == 0 || content.height == 0 || content.width < 8 {
        return None;
    }
    let w = u16::try_from(scrollback_pill_label(scrollback).chars().count()).ok()?;
    if w >= content.width {
        return None;
    }
    Some(Rect::new(content.right() - w, content.y, w, 1))
}

fn render_screen(
    screen: &vt100::Screen,
    area: Rect,
    buf: &mut Buffer,
    show_cursor: bool,
    cursor_style: Style,
    overlay: Option<ScreenOverlay<'_>>,
) {
    let has_overlay = overlay
        .as_ref()
        .is_some_and(|o| o.selection.is_some() || o.copy.is_some() || o.link.is_some());
    if !has_overlay {
        let base_style = Style::reset();
        for row in 0..area.height {
            let Some(cells) = screen.row_cells(row) else {
                continue;
            };
            let buf_y = area.y + row;
            for (col, screen_cell) in cells.take(usize::from(area.width)).enumerate() {
                let fg = screen_cell.fgcolor();
                let bg = screen_cell.bgcolor();
                let plain = fg == vt100::Color::Default
                    && bg == vt100::Color::Default
                    && !screen_cell.bold()
                    && !screen_cell.italic()
                    && !screen_cell.underline()
                    && !screen_cell.inverse()
                    && !screen_cell.dim();
                if plain && !screen_cell.has_contents() {
                    continue;
                }
                let cell = &mut buf[(area.x + col as u16, buf_y)];
                cell.set_symbol(if screen_cell.has_contents() {
                    screen_cell.contents()
                } else {
                    " "
                });
                if plain {
                    cell.set_style(base_style);
                } else {
                    let mut modifier = Modifier::empty();
                    if screen_cell.bold() {
                        modifier |= Modifier::BOLD;
                    }
                    if screen_cell.italic() {
                        modifier |= Modifier::ITALIC;
                    }
                    if screen_cell.underline() {
                        modifier |= Modifier::UNDERLINED;
                    }
                    if screen_cell.inverse() {
                        modifier |= Modifier::REVERSED;
                    }
                    if screen_cell.dim() {
                        modifier |= Modifier::DIM;
                    }
                    cell.set_style(
                        base_style
                            .fg(terminal_color(fg))
                            .bg(terminal_color(bg))
                            .add_modifier(modifier),
                    );
                }
            }
        }
    } else if let Some(ov) = overlay.as_ref() {
        for row in 0..area.height {
            let Some(cells) = screen.row_cells(row) else {
                continue;
            };
            let buf_y = area.y + row;
            for (col, screen_cell) in cells.take(usize::from(area.width)).enumerate() {
                let col_u16 = col as u16;
                let in_mouse_sel = ov
                    .selection
                    .is_some_and(|sel| sel.contains_cell(ov.pane, col_u16, row));
                let in_copy_sel = ov.copy.is_some_and(|c| c.contains_cell(col_u16, row));
                let in_link = ov
                    .link
                    .is_some_and(|l| l.contains_cell(ov.pane, col_u16, row));

                if !in_mouse_sel
                    && !in_copy_sel
                    && !in_link
                    && !screen_cell.has_contents()
                    && screen_cell.fgcolor() == vt100::Color::Default
                    && screen_cell.bgcolor() == vt100::Color::Default
                    && !screen_cell.bold()
                    && !screen_cell.italic()
                    && !screen_cell.underline()
                    && !screen_cell.inverse()
                    && !screen_cell.dim()
                {
                    continue;
                }
                let cell = &mut buf[(area.x + col_u16, buf_y)];
                cell.set_symbol(if screen_cell.has_contents() {
                    screen_cell.contents()
                } else {
                    " "
                });
                let mut modifier = Modifier::empty();
                if screen_cell.bold() {
                    modifier |= Modifier::BOLD;
                }
                if screen_cell.italic() {
                    modifier |= Modifier::ITALIC;
                }
                if screen_cell.underline() || in_link {
                    modifier |= Modifier::UNDERLINED;
                }
                if screen_cell.inverse() {
                    modifier |= Modifier::REVERSED;
                }
                if screen_cell.dim() {
                    modifier |= Modifier::DIM;
                }
                if in_mouse_sel || in_copy_sel {
                    cell.set_style(
                        ov.theme
                            .pair(Role::SelectionFg, Role::SelectionBg)
                            .add_modifier(modifier),
                    );
                } else if in_link {
                    cell.set_style(
                        Style::reset()
                            .fg(ov.theme.color(Role::Accent))
                            .bg(terminal_color(screen_cell.bgcolor()))
                            .add_modifier(modifier | Modifier::UNDERLINED),
                    );
                } else {
                    cell.set_style(
                        Style::reset()
                            .fg(terminal_color(screen_cell.fgcolor()))
                            .bg(terminal_color(screen_cell.bgcolor()))
                            .add_modifier(modifier),
                    );
                }
            }
        }
    }
    if let Some(copy) = overlay.as_ref().and_then(|o| o.copy)
        && copy.row < area.height
        && copy.col < area.width
    {
        let cell = &mut buf[(area.x + copy.col, area.y + copy.row)];
        cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
        return;
    }
    if !show_cursor || screen.hide_cursor() {
        return;
    }
    let (cursor_row, cursor_col) = screen.cursor_position();
    let cursor_row =
        cursor_row.saturating_add(u16::try_from(screen.scrollback()).unwrap_or(u16::MAX));
    if cursor_row >= area.height || cursor_col >= area.width {
        return;
    }
    let cell = &mut buf[(area.x + cursor_col, area.y + cursor_row)];
    if screen
        .cell(cursor_row, cursor_col)
        .is_some_and(vt100::Cell::has_contents)
    {
        cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
    } else {
        cell.set_symbol("█");
        cell.set_style(cursor_style);
    }
}

fn host_badge(host: Option<&String>, show_local_host: bool) -> String {
    if let Some(host) = host {
        format!(" [{}]", display_host(host))
    } else if show_local_host {
        " [local]".to_owned()
    } else {
        String::new()
    }
}

fn latency_note(pane: &Pane) -> String {
    if !matches!(pane.connection, PaneConnection::Live) {
        return String::new();
    }
    pane.latency_ms
        .map(|latency| format!(" · {latency}ms"))
        .unwrap_or_default()
}

fn render_tab_bar(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer, focused: bool) {
    if area.is_empty() {
        return;
    }
    let theme = cx.theme;
    let bar_bg = theme.pair(Role::TextMuted, Role::HeaderBg);
    buf.set_style(area, bar_bg);

    // When in a terminal modal mode (Prefix / Resize / Copy / Navigate), replace the tab bar
    // with the contextual mode bar.
    if state.mode != modes::TerminalMode::Normal {
        state.last_tab_hits.borrow_mut().clear();
        modes::render_mode_bar(&state.mode, theme, area, buf);
        return;
    }

    let mut hits = Vec::new();
    let mut x = area.x;
    let right_limit = area.right();

    // Left: rail toggle pill
    let rail_label = if state.rail_open { " ◧ " } else { " ◨ " };
    let rail_w = 3u16.min(right_limit.saturating_sub(x));
    if rail_w > 0 {
        let rect = Rect::new(x, area.y, rail_w, 1);
        let pill_style = if state.rail_open {
            theme.pair(Role::Accent, Role::HeaderBg)
        } else {
            bar_bg
        };
        buf.set_stringn(x, area.y, rail_label, usize::from(rail_w), pill_style);
        hits.push((rect, TabBarHit::ToggleRail));
        x = x.saturating_add(rail_w);
    }

    // Reserve right side: [ZOOM] [SYNC] [Machines N] [ × ]
    let mut right_cursor = right_limit;

    // Close panel button
    let close_w = 3u16.min(right_cursor.saturating_sub(x));
    if close_w > 0 {
        right_cursor = right_cursor.saturating_sub(close_w);
        let rect = Rect::new(right_cursor, area.y, close_w, 1);
        buf.set_stringn(
            rect.x,
            rect.y,
            " × ",
            usize::from(close_w),
            theme.pair(Role::TextMuted, Role::HeaderBg),
        );
        hits.push((rect, TabBarHit::ClosePanel));
    }

    // Machines status badge
    let online_hosts = state
        .remote_machines
        .iter()
        .filter(|m| m.status == overlays::MachineStatus::Online)
        .count();
    let total_hosts = state.remote_machines.len();
    let machines_label = if total_hosts == 0 {
        " ◉ Local ".to_owned()
    } else {
        format!(" ◉ {online_hosts}/{total_hosts} ")
    };
    let machines_w = u16::try_from(machines_label.chars().count()).unwrap_or(0);
    if right_cursor.saturating_sub(x) > machines_w + 6 {
        right_cursor = right_cursor.saturating_sub(machines_w);
        let rect = Rect::new(right_cursor, area.y, machines_w, 1);
        buf.set_stringn(
            rect.x,
            rect.y,
            &machines_label,
            usize::from(machines_w),
            theme.pair(
                if online_hosts > 0 {
                    Role::Success
                } else {
                    Role::TextMuted
                },
                Role::HeaderBg,
            ),
        );
        hits.push((rect, TabBarHit::OpenMachines));
    }

    // Active pane label, host, connection state, latency notes
    let active_tab = state.tabs.get(state.tab);
    let mut right_notes = String::new();
    if let Some(tab) = active_tab
        && let Some(shell) = tab.panes.get(tab.active)
    {
        if tab.panes.len() == 1 || tab.zoomed {
            let label = pane_name(shell, cx);
            if !label.is_empty() {
                right_notes.push_str(&format!(" · {label}"));
            }
        }
        if let Some(host) = shell.host.as_deref() {
            right_notes.push_str(&format!(" [{}]", display_host(host)));
        }
        match shell.connection {
            PaneConnection::Connecting => right_notes.push_str(" · connecting…"),
            PaneConnection::Reconnecting => right_notes.push_str(" · reconnecting…"),
            PaneConnection::Syncing => right_notes.push_str(" · resyncing…"),
            PaneConnection::Live | PaneConnection::Local => {}
        }
        if shell.ended {
            right_notes.push_str(" · Exited");
        }
        right_notes.push_str(&latency_note(shell));
    }

    // Middle: tabs with rolled-up agent state dots + "+" new tab button
    for (index, tab) in state.tabs.iter().enumerate() {
        if x >= right_cursor {
            break;
        }
        let is_selected = index == state.tab;
        let rolled = agent::rollup_state(
            tab.panes
                .iter()
                .filter_map(|p| p.agent.as_ref().map(|a| a.state)),
        );
        let dot = rolled
            .map(|s| format!("{} ", s.indicator(state.distinct_symbols)))
            .unwrap_or_default();
        let zoom_mark = if tab.zoomed { " [Z]" } else { "" };
        let name = if let Some(custom) = &tab.name {
            custom.clone()
        } else if is_selected {
            format!("Terminal {}/{}", index + 1, state.tabs.len())
        } else {
            format!("Tab {}", index + 1)
        };
        let label = format!(" {dot}{name}{zoom_mark} ");
        let avail = right_cursor.saturating_sub(x);
        let width = u16::try_from(label.chars().count())
            .unwrap_or(avail)
            .min(avail);
        if width == 0 {
            break;
        }
        let rect = Rect::new(x, area.y, width, 1);
        let tab_style = if is_selected {
            if focused {
                theme
                    .pair(Role::SelectionFg, Role::SelectionBg)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme
                    .pair(Role::Text, Role::HeaderBg)
                    .add_modifier(Modifier::BOLD)
            }
        } else {
            theme.pair(Role::TextMuted, Role::HeaderBg)
        };
        buf.set_style(rect, tab_style);
        buf.set_stringn(x, area.y, &label, usize::from(width), tab_style);
        if let Some(agent_state) = rolled
            && width >= 2
        {
            let dot_style = theme.fg(agent_state.role()).bg(if is_selected && focused {
                theme.color(Role::SelectionBg)
            } else {
                theme.color(Role::HeaderBg)
            });
            buf.set_stringn(
                x + 1,
                area.y,
                agent_state.indicator(state.distinct_symbols),
                1,
                dot_style,
            );
        }
        hits.push((rect, TabBarHit::SelectTab(index)));
        x = x.saturating_add(width);
        if x < right_cursor {
            buf.set_stringn(x, area.y, "│", 1, theme.pair(Role::Border, Role::HeaderBg));
            x = x.saturating_add(1);
        }
    }

    // "+" New tab button right after tabs
    if right_cursor.saturating_sub(x) >= 3 {
        let rect = Rect::new(x, area.y, 3, 1);
        buf.set_stringn(
            x,
            area.y,
            " + ",
            3,
            theme.pair(Role::TextMuted, Role::HeaderBg),
        );
        hits.push((rect, TabBarHit::NewTab));
        x = x.saturating_add(3);
    }

    // Clickable Zoomed / SYNC pills right after "+" so top-right toasts never cover them
    if active_tab.is_some_and(|tab| tab.zoomed) && right_cursor.saturating_sub(x) >= 8 {
        let w = 8u16;
        let rect = Rect::new(x, area.y, w, 1);
        buf.set_stringn(
            rect.x,
            rect.y,
            " Zoomed ",
            usize::from(w),
            theme
                .pair(Role::TextInverse, Role::Accent)
                .add_modifier(Modifier::BOLD),
        );
        hits.push((rect, TabBarHit::ToggleZoom));
        x = x.saturating_add(w);
    }
    if state.broadcast && right_cursor.saturating_sub(x) >= 6 {
        let w = 6u16;
        let rect = Rect::new(x, area.y, w, 1);
        buf.set_stringn(
            rect.x,
            rect.y,
            " SYNC ",
            usize::from(w),
            theme
                .pair(Role::TextInverse, Role::Warning)
                .add_modifier(Modifier::BOLD),
        );
        hits.push((rect, TabBarHit::ToggleSync));
        x = x.saturating_add(w);
    }

    // Fill remaining space between "+" and Machines badge with active pane / mode notes
    if !right_notes.is_empty() && right_cursor > x {
        right_notes.push(' ');
        let avail = right_cursor.saturating_sub(x);
        let notes_w = u16::try_from(right_notes.chars().count())
            .unwrap_or(avail)
            .min(avail);
        buf.set_stringn(
            x,
            area.y,
            &right_notes,
            usize::from(notes_w),
            theme.pair(
                if focused { Role::Text } else { Role::TextMuted },
                Role::HeaderBg,
            ),
        );
    }

    *state.last_tab_hits.borrow_mut() = hits;
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Terminal;
    let Some(tab) = state.tabs.get(state.tab) else {
        return;
    };
    let theme = cx.theme;
    let style = theme.pair(Role::Text, Role::TerminalBg);
    buf.set_style(area, style);

    let surface = surface_layout(state, area, cx.layout.terminal_dock, cx.layout.chat_shown);

    // Optional left border between Chat and Terminal
    if surface.left_border && area.width > 0 {
        let border_role = if focused || state.dragging {
            Role::BorderFocus
        } else {
            Role::Border
        };
        let border_style = theme.fg(border_role);
        for y in area.y..area.bottom() {
            buf.set_stringn(area.x, y, "│", 1, border_style);
        }
    }

    // Terminal tab bar (or contextual mode bar) at top or bottom
    render_tab_bar(state, cx, surface.bar, buf, focused);

    // Agents + Machines left rail
    if let Some(rail_area) = surface.rail {
        let agents = build_rail_agents(state);
        let local_tabs: Vec<rail::RailLocalTabRow> = state
            .tabs
            .iter()
            .enumerate()
            .map(|(idx, t)| rail::RailLocalTabRow {
                tab: idx,
                label: tab_display_name(t, idx),
                panes: t.panes.len(),
                state: agent::rollup_state(
                    t.panes
                        .iter()
                        .filter_map(|p| p.agent.as_ref().map(|a| a.state)),
                ),
                active: idx == state.tab,
            })
            .collect();
        let sessions = build_rail_sessions(state);
        let local_panes = state
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter())
            .filter(|p| p.host.is_none())
            .count();
        let nav_cursor = match &state.mode {
            modes::TerminalMode::Navigate(nav) => Some(nav.cursor),
            _ => None,
        };
        let rendered = rail::render_rail(
            rail_area,
            &agents,
            &local_tabs,
            &state.remote_machines,
            &sessions,
            local_panes,
            &state.collapsed_machines,
            state.distinct_symbols,
            nav_cursor,
            theme,
            buf,
        );
        *state.last_rail_hits.borrow_mut() = rendered.hits;
        *state.last_nav_actions.borrow_mut() = rendered.nav_actions;
    } else {
        state.last_rail_hits.borrow_mut().clear();
        state.last_nav_actions.borrow_mut().clear();
    }

    let shell = &tab.panes[tab.active];
    let show_local_host = tab.panes.iter().any(|pane| pane.host.is_some());
    let pane_count = tab.panes.len();
    let regions = terminal_regions_in_content(surface.content, &tab.splits, shell.id, tab.zoomed);
    for divider in regions.dividers {
        let symbol = match divider.axis {
            SplitAxis::Columns => "│",
            SplitAxis::Rows => "─",
        };
        let role = if state.split_drag == Some(divider.node) {
            Role::BorderFocus
        } else {
            Role::Border
        };
        for y in divider.area.y..divider.area.bottom() {
            for x in divider.area.x..divider.area.right() {
                buf.set_stringn(x, y, symbol, 1, theme.fg(role));
            }
        }
    }
    for (id, rect) in regions.panes {
        if rect.is_empty() {
            continue;
        }
        let Some((pane_index, pane)) = tab.panes.iter().enumerate().find(|(_, p)| p.id == id)
        else {
            continue;
        };
        let is_active = id == shell.id;
        if pane_has_header(pane.kind, pane_count, tab.zoomed, rect) {
            let (mark, mark_role) = if pane.ended {
                ("×", Role::Error)
            } else if let Some(agent) = &pane.agent {
                (
                    agent.state.indicator(state.distinct_symbols),
                    agent.state.role(),
                )
            } else if is_active && focused {
                ("●", Role::Accent)
            } else {
                ("○", Role::TextMuted)
            };
            let agent_note = pane
                .agent
                .as_ref()
                .map(|a| format!(" {}", a.display_name))
                .unwrap_or_default();
            let name = pane_name(pane, cx);
            let host_note = host_badge(pane.host.as_ref(), show_local_host);
            let connection_note = match pane.connection {
                PaneConnection::Connecting => " · connecting…",
                PaneConnection::Reconnecting => " · reconnecting…",
                PaneConnection::Syncing => " · resyncing…",
                PaneConnection::Live | PaneConnection::Local => "",
            };
            let latency_note = latency_note(pane);
            let ended_note = if pane.ended { " · exited" } else { "" };
            let sync_note = if tab.orchestrator == Some(pane.id) {
                " · orchestrator"
            } else if state.broadcast && !pane.ended {
                " · sync"
            } else {
                ""
            };
            let bar_style = if is_active && focused {
                theme.pair(Role::SelectionFg, Role::SelectionBg)
            } else if pane.ended {
                theme.pair(Role::Error, Role::HeaderBg)
            } else if matches!(
                pane.connection,
                PaneConnection::Connecting | PaneConnection::Reconnecting | PaneConnection::Syncing
            ) {
                theme.pair(Role::Warning, Role::HeaderBg)
            } else {
                theme.pair(Role::TextMuted, Role::HeaderBg)
            };
            let bar = Rect::new(rect.x, rect.y, rect.width, 1);
            buf.set_style(bar, bar_style);
            let close_btn = pane_close_button(rect);
            let text_width = close_btn.map_or(rect.width, |btn| btn.x.saturating_sub(rect.x));
            buf.set_stringn(
                rect.x,
                rect.y,
                format!(
                    " {mark}{agent_note} [{}] {name}{host_note}{connection_note}{latency_note}{ended_note}{sync_note}",
                    pane_index + 1
                ),
                usize::from(text_width),
                bar_style,
            );
            if text_width >= 2 {
                let bg = if is_active && focused {
                    theme.color(Role::SelectionBg)
                } else {
                    theme.color(Role::HeaderBg)
                };
                buf.set_stringn(rect.x + 1, rect.y, mark, 1, theme.fg(mark_role).bg(bg));
            }
            if let Some(btn) = close_btn {
                buf.set_stringn(btn.x, btn.y, " × ", usize::from(btn.width), bar_style);
            }
        }
        let content = pane_content(pane.kind, pane_count, tab.zoomed, rect);
        if content.is_empty() {
            continue;
        }
        if let Some(parser) = &pane.parser {
            let selection = state.mouse_selection.as_ref().filter(|sel| sel.pane == id);
            let copy_overlay = if is_active {
                match &state.mode {
                    modes::TerminalMode::Copy(copy) => Some(copy),
                    _ => None,
                }
            } else {
                None
            };
            let link = state.hovered_link.as_ref().filter(|l| l.pane == id);
            let overlay = (selection.is_some() || copy_overlay.is_some() || link.is_some())
                .then_some(ScreenOverlay {
                    pane: id,
                    selection,
                    copy: copy_overlay,
                    link,
                    theme,
                });
            let scrollback = parser.screen().scrollback();
            render_screen(
                parser.screen(),
                content,
                buf,
                focused && is_active && !pane.ended && scrollback == 0,
                cx.theme.fg(Role::TextMuted),
                overlay,
            );
            if let Some(pill) = scrollback_pill_rect(content, scrollback) {
                let label = scrollback_pill_label(scrollback);
                buf.set_stringn(
                    pill.x,
                    pill.y,
                    label,
                    usize::from(pill.width),
                    theme
                        .pair(Role::TextInverse, Role::Accent)
                        .add_modifier(Modifier::BOLD),
                );
            }
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let theme = cx.theme;

    // 1. Floating popup scratch terminal (prefix+t)
    if let Some(popup) = &state.popup {
        let popup_rect = overlays::popup_area(area);
        if popup_rect.width >= 6 && popup_rect.height >= 4 {
            Clear.render(popup_rect, buf);
            let title = if state.mode == modes::TerminalMode::Prefix {
                " Popup Terminal · press t/q/Esc to close "
            } else {
                " Popup Terminal · Ctrl+B t to close "
            };
            Block::new()
                .borders(Borders::ALL)
                .title(title)
                .border_style(theme.fg(Role::BorderFocus))
                .style(theme.pair(Role::Text, Role::TerminalBg))
                .render(popup_rect, buf);
            let inner = Rect::new(
                popup_rect.x + 1,
                popup_rect.y + 1,
                popup_rect.width.saturating_sub(2),
                popup_rect.height.saturating_sub(2),
            );
            if let Some(parser) = &popup.parser {
                render_screen(
                    parser.screen(),
                    inner,
                    buf,
                    !popup.ended && parser.screen().scrollback() == 0,
                    theme.fg(Role::TextMuted),
                    None,
                );
            }
        }
    }

    // 2. Go To picker overlay (prefix+g)
    if let Some(goto) = &state.goto {
        let entries = build_goto_entries(state);
        goto.render(&entries, state.distinct_symbols, area, theme, buf);
    }

    // 3. Machines & remote connections modal (prefix+m)
    if let Some(modal) = &state.machines_modal {
        let local_panes = state
            .tabs
            .iter()
            .flat_map(|t| t.panes.iter())
            .filter(|p| p.host.is_none())
            .count();
        modal.render(&state.remote_machines, local_panes, area, theme, buf);
    }

    // 4. Right-click context menu
    if let Some(menu) = &state.context_menu {
        menu.render(area, theme, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Msg, Operation, PaneConnection, PaneId, PaneKind, Replies, RestoredShell, RestoredSplit,
        RestoredSplitAxis, RestoredTabSplit, ScrollbackViewportRestore, anchored_scrollback_offset,
        encode_mouse_event, parse_attach_target, parse_spawn_target, search_scrollback,
        shell_split_layouts, shell_tasks, viewport_anchor, viewport_row_hash,
    };
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render, type_text};
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use hl_core::EngineCommand;
    use std::path::PathBuf;

    fn assert_split_pane(split: &crate::layout::Splits<PaneId>, expected: PaneId) {
        let crate::layout::Splits::Pane(id) = split else {
            panic!("expected a leaf pane");
        };
        assert_eq!(*id, expected);
    }

    #[test]
    fn restored_shell_spawn_carries_exact_mux_identity() {
        let mut state = booted(100, 30);
        let effects = update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: Some(PathBuf::from("/tmp/project")),
                host: Some("builder".into()),
                label: Some("deploy shell".into()),
                manual_label: true,
                mux_session: Some("session:00000000-0000-0000-0000-000000000001".into()),
                mux_pane: Some("pane:00000000-0000-0000-0000-000000000002".into()),
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            })),
        );
        let spawn = effects.iter().find_map(|effect| match effect {
            Effect::Terminal(Operation::Spawn {
                cwd,
                host,
                mux_session,
                mux_pane,
                ..
            }) => Some((
                cwd.clone(),
                host.clone(),
                mux_session.clone(),
                mux_pane.clone(),
            )),
            _ => None,
        });
        assert_eq!(
            spawn,
            Some((
                Some(PathBuf::from("/tmp/project")),
                Some("builder".into()),
                Some("session:00000000-0000-0000-0000-000000000001".into()),
                Some("pane:00000000-0000-0000-0000-000000000002".into())
            ))
        );
        assert_eq!(
            state.terminal.tabs[0].panes[0].label.as_deref(),
            Some("deploy shell")
        );
        let pane = state.terminal.tabs[0].panes[0].id;
        update(
            &mut state,
            Action::Terminal(Msg::Label {
                pane,
                label: "process title".into(),
            }),
        );
        assert_eq!(
            state.terminal.tabs[0].panes[0].label.as_deref(),
            Some("deploy shell")
        );
    }

    #[test]
    fn restored_shell_recovers_scrollback_viewport_when_live() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 5,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        let bytes = (0..100)
            .map(|line| format!("scrollback line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );
        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref());
        assert_eq!(parser.map(|parser| parser.screen().scrollback()), Some(5));
        let first_rows = parser
            .map(|parser| parser.screen().scrollback_rows())
            .unwrap();

        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Reconnecting,
            }),
        );
        let bytes = (0..120)
            .map(|line| format!("reconnected line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );
        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref());
        let second_rows = parser
            .map(|parser| parser.screen().scrollback_rows())
            .unwrap();
        assert!(second_rows > first_rows);
        assert_eq!(
            parser.map(|parser| parser.screen().scrollback()),
            Some(5 + second_rows - first_rows)
        );
    }

    #[test]
    fn restored_shell_tracks_scrollback_viewport_across_detached_output() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 5,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        let bytes = (0..100)
            .map(|line| format!("baseline line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        let baseline_rows = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .map(|parser| parser.screen().scrollback_rows())
            .unwrap();
        if let Some(pane) = state.terminal.by_id(pane) {
            pane.restore_scrollback_offset = Some(ScrollbackViewportRestore {
                offset: 5,
                scrollback_rows: Some(baseline_rows),
                scrollback_generation: None,
                anchor: Vec::new(),
            });
        }

        let bytes = (0..20)
            .map(|line| format!("detached line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        let len = bytes.len();
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                bytes: bytes.into(),
                len,
            }),
        );
        let restored_rows = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .map(|parser| parser.screen().scrollback_rows())
            .unwrap();
        assert!(restored_rows > baseline_rows);
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );

        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref());
        assert_eq!(
            parser.map(|parser| parser.screen().scrollback()),
            Some(5 + restored_rows.saturating_sub(baseline_rows))
        );
    }

    #[test]
    fn scrollback_generation_counts_archived_rows_through_eviction() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 20, 4, Replies::default());
        for line in 0..20 {
            parser.process(format!("line {line}\r\n").as_bytes());
        }
        assert_eq!(parser.screen().scrollback_rows(), 4);
        let generation = parser.screen().scrollback_generation();
        assert!(generation > 4);

        parser.process(b"another\r\n");
        assert_eq!(parser.screen().scrollback_rows(), 4);
        assert_eq!(parser.screen().scrollback_generation(), generation + 1);
    }

    #[test]
    fn tracked_scrollback_generation_restores_offset_without_anchor_scan() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 5,
                scrollback_rows: 0,
                scrollback_generation: 100,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        state.terminal.by_id(pane).unwrap().scrollback = 60;
        let bytes = (0..100)
            .map(|line| format!("generation line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::ScrollbackGeneration {
                pane,
                generation: 140,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );

        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .unwrap();
        assert_eq!(parser.screen().scrollback_rows(), 60);
        assert_eq!(parser.screen().scrollback_generation(), 140);
        assert!(parser.callbacks().scrollback_generation_tracked);
        assert_eq!(parser.screen().scrollback(), 45);
    }

    #[test]
    fn evicted_generation_target_clamps_without_losing_scrollback() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 50,
                scrollback_rows: 60,
                scrollback_generation: 100,
                scrollback_anchor: vec![1, 2, 3],
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        state.terminal.by_id(pane).unwrap().scrollback = 60;
        let bytes = (0..100)
            .map(|line| format!("evicted line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::ScrollbackGeneration {
                pane,
                generation: 140,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );

        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .unwrap();
        assert_eq!(parser.screen().scrollback_rows(), 60);
        assert_eq!(parser.screen().scrollback(), 60);
    }

    #[test]
    fn incorrect_scrollback_generation_falls_back_to_viewport_anchor() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        state.terminal.by_id(pane).unwrap().scrollback = 60;
        let bytes = (0..100)
            .map(|line| format!("fallback line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::ScrollbackGeneration {
                pane,
                generation: 200,
            }),
        );
        let anchor = {
            let parser = state
                .terminal
                .by_id(pane)
                .and_then(|pane| pane.parser.as_mut())
                .unwrap();
            parser.screen_mut().set_scrollback(5);
            let anchor = viewport_anchor(parser.screen());
            parser.screen_mut().set_scrollback(0);
            anchor
        };
        assert!(!anchor.is_empty());
        state
            .terminal
            .by_id(pane)
            .unwrap()
            .restore_scrollback_offset = Some(ScrollbackViewportRestore {
            offset: 5,
            scrollback_rows: None,
            scrollback_generation: Some(150),
            anchor,
        });

        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );

        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .unwrap();
        assert_eq!(parser.screen().scrollback(), 5);
    }

    #[test]
    fn shell_tasks_capture_viewport_anchor_hashes() {
        let mut state = booted(100, 30);
        let pane = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("split shell did not spawn");
        let bytes = (0..80)
            .map(|line| format!("captured anchor line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        let parser = state.terminal.by_id(pane).unwrap().parser.as_mut().unwrap();
        parser.screen_mut().set_scrollback(5);
        let expected = viewport_anchor(parser.screen());

        let tasks = shell_tasks(&state.terminal);
        let task = tasks.iter().find(|task| task.id == pane.number()).unwrap();
        assert!(!task.scrollback_anchor.is_empty());
        assert_eq!(task.scrollback_anchor, expected);
        assert!(task.scrollback_generation > 0);
    }

    #[test]
    fn persisted_viewport_anchor_restores_after_restart() {
        let mut state = booted(100, 30);
        let anchor = (10..13)
            .map(|line| viewport_row_hash(&format!("saturated line {line}")))
            .collect();
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 1,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: anchor,
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        state.terminal.by_id(pane).unwrap().scrollback = 60;
        let bytes = (0..80)
            .map(|line| format!("saturated line {line}\r\n"))
            .collect::<String>()
            .into_bytes();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );

        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .unwrap();
        let first_row = parser.screen().rows(0, 100).next().unwrap();
        assert!(
            first_row.trim_start().starts_with("saturated line 10"),
            "unexpected first row: {first_row:?}"
        );
    }

    #[test]
    fn viewport_anchor_hashes_find_rows_after_scrollback_growth() {
        let mut parser = vt100::Parser::new_with_callbacks(5, 20, 100, Replies::default());
        let lines = |start: usize, end: usize| {
            (start..end)
                .map(|line| format!("anchor line {line}\r\n"))
                .collect::<String>()
        };
        parser.process(lines(0, 20).as_bytes());
        let rows: Vec<String> = parser
            .screen()
            .scrollback_rows_detailed(0, 20)
            .map(|(row, _)| row)
            .chain(parser.screen().rows(0, 20))
            .collect();
        let anchor = rows[7..10]
            .iter()
            .map(|row| viewport_row_hash(row))
            .collect::<Vec<_>>();
        let initial_rows = parser.screen().scrollback_rows();
        assert_eq!(
            anchored_scrollback_offset(parser.screen(), &anchor),
            Some(initial_rows - 7)
        );

        parser.process(lines(20, 25).as_bytes());
        let grown_rows = parser.screen().scrollback_rows();
        assert!(grown_rows > initial_rows);
        assert_eq!(
            anchored_scrollback_offset(parser.screen(), &anchor),
            Some(grown_rows - 7)
        );
    }

    #[test]
    fn restored_shell_anchors_viewport_when_scrollback_evicts_rows() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab: true,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 8,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            })),
        );
        let pane = state.terminal.active().unwrap().id;
        state.terminal.by_id(pane).unwrap().scrollback = 60;
        let resync = |pane, lines: usize| {
            let bytes = (0..lines)
                .map(|line| format!("saturated line {line}\r\n"))
                .collect::<String>()
                .into_bytes();
            Action::Terminal(Msg::Resync {
                pane,
                bytes,
                scrollback_complete: true,
            })
        };
        update(&mut state, resync(pane, 80));
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );
        let before_rows: Vec<String> = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .map(|parser| parser.screen().rows(0, 100).collect())
            .unwrap();

        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Reconnecting,
            }),
        );
        update(&mut state, resync(pane, 120));
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );

        let parser = state
            .terminal
            .by_id(pane)
            .and_then(|pane| pane.parser.as_ref())
            .unwrap();
        let after_rows: Vec<String> = parser.screen().rows(0, 100).collect();
        assert_eq!(after_rows, before_rows);
        assert!(parser.screen().scrollback() > 8);
    }

    #[test]
    fn restored_shells_reconstruct_tab_grouping() {
        let mut state = booted(100, 30);
        let restored = |tab, new_tab, tab_zoomed| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: Some("builder".into()),
                label: None,
                manual_label: false,
                mux_session: Some("session:00000000-0000-0000-0000-000000000001".into()),
                mux_pane: Some("pane:00000000-0000-0000-0000-000000000002".into()),
                tab: Some(tab),
                new_tab,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            }))
        };
        update(&mut state, restored(0, true, true));
        update(&mut state, restored(0, false, true));
        update(&mut state, restored(1, true, false));

        assert_eq!(state.terminal.tabs.len(), 2);
        assert_eq!(state.terminal.tabs[0].panes.len(), 2);
        assert_eq!(state.terminal.tabs[1].panes.len(), 1);
        assert!(state.terminal.tabs[0].zoomed);
        assert!(!state.terminal.tabs[1].zoomed);
    }

    #[test]
    fn restored_tab_splits_reconstruct_custom_layouts() {
        let mut state = booted(100, 30);
        let restored = |new_tab| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            }))
        };
        update(&mut state, restored(true));
        update(&mut state, restored(false));
        update(&mut state, restored(false));
        let ids = state.terminal.tabs[0]
            .panes
            .iter()
            .map(|pane| pane.id)
            .collect::<Vec<_>>();
        let split = RestoredSplit::Pair {
            axis: RestoredSplitAxis::Columns,
            first: Box::new(RestoredSplit::Leaf(0)),
            second: Box::new(RestoredSplit::Pair {
                axis: RestoredSplitAxis::Rows,
                first: Box::new(RestoredSplit::Leaf(1)),
                second: Box::new(RestoredSplit::Leaf(2)),
                first_weight: 2,
                second_weight: 1,
            }),
            first_weight: 3,
            second_weight: 1,
        };
        update(
            &mut state,
            Action::Terminal(Msg::RestoreTabSplits(vec![RestoredTabSplit {
                tab: 0,
                split,
            }])),
        );
        let crate::layout::Splits::Pair {
            axis,
            first,
            second,
            first_weight,
            second_weight,
        } = &state.terminal.tabs[0].splits
        else {
            panic!("restored layout is not a split");
        };
        assert_eq!(*axis, crate::layout::SplitAxis::Columns);
        assert_eq!(*first_weight, 3);
        assert_eq!(*second_weight, 1);
        assert_split_pane(first, ids[0]);
        let crate::layout::Splits::Pair {
            axis: second_axis,
            first: second_first,
            second: second_second,
            first_weight: nested_first_weight,
            second_weight: nested_second_weight,
        } = &**second
        else {
            panic!("restored nested layout is not a split");
        };
        assert_eq!(*second_axis, crate::layout::SplitAxis::Rows);
        assert_eq!(*nested_first_weight, 2);
        assert_eq!(*nested_second_weight, 1);
        assert_split_pane(second_first, ids[1]);
        assert_split_pane(second_second, ids[2]);
    }

    #[test]
    fn deferred_restored_shells_spawn_once_after_their_split_is_restored() {
        let mut state = booted(100, 30);
        let restored = |new_tab| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: true,
            }))
        };
        let first = update(&mut state, restored(true));
        let second = update(&mut state, restored(false));
        assert!(
            !first
                .iter()
                .chain(&second)
                .any(|effect| matches!(effect, Effect::Terminal(Operation::Spawn { .. })))
        );

        let effects = update(
            &mut state,
            Action::Terminal(Msg::RestoreTabSplits(vec![RestoredTabSplit {
                tab: 0,
                split: RestoredSplit::Pair {
                    axis: RestoredSplitAxis::Columns,
                    first: Box::new(RestoredSplit::Leaf(0)),
                    second: Box::new(RestoredSplit::Leaf(1)),
                    first_weight: 2,
                    second_weight: 1,
                },
            }])),
        );
        let spawns = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Terminal(Operation::Spawn { .. })))
            .count();
        assert_eq!(spawns, 2);
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::Terminal(Operation::Resize { .. })))
        );
    }

    #[test]
    fn invalid_restored_splits_fall_back_to_the_generated_layout() {
        let mut state = booted(100, 30);
        let restored = |new_tab| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: true,
            }))
        };
        update(&mut state, restored(true));
        update(&mut state, restored(false));

        let effects = update(
            &mut state,
            Action::Terminal(Msg::RestoreTabSplits(vec![RestoredTabSplit {
                tab: 0,
                split: RestoredSplit::Pair {
                    axis: RestoredSplitAxis::Columns,
                    first: Box::new(RestoredSplit::Leaf(0)),
                    second: Box::new(RestoredSplit::Leaf(0)),
                    first_weight: 1,
                    second_weight: 1,
                },
            }])),
        );
        let spawns = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::Terminal(Operation::Spawn { .. })))
            .count();
        assert_eq!(spawns, 2);
        assert!(
            state.terminal.tabs[0]
                .panes
                .iter()
                .all(|pane| !pane.defer_layout)
        );
    }

    #[test]
    fn shell_split_layouts_use_the_order_restoration_will_recreate() {
        let mut state = booted(100, 30);
        let restored = |new_tab| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            }))
        };
        update(&mut state, restored(true));
        update(&mut state, restored(false));
        update(&mut state, restored(false));
        let ids = state.terminal.tabs[0]
            .panes
            .iter()
            .map(|pane| pane.id)
            .collect::<Vec<_>>();
        let tab = &mut state.terminal.tabs[0];
        tab.active = 1;
        tab.splits = crate::layout::Splits::Pair {
            axis: crate::layout::SplitAxis::Columns,
            first: Box::new(crate::layout::Splits::Pane(ids[0])),
            second: Box::new(crate::layout::Splits::Pair {
                axis: crate::layout::SplitAxis::Rows,
                first: Box::new(crate::layout::Splits::Pane(ids[1])),
                second: Box::new(crate::layout::Splits::Pane(ids[2])),
                first_weight: 1,
                second_weight: 1,
            }),
            first_weight: 1,
            second_weight: 1,
        };

        let layouts = shell_split_layouts(&state.terminal);
        let expected = RestoredSplit::Pair {
            axis: RestoredSplitAxis::Columns,
            first: Box::new(RestoredSplit::Leaf(0)),
            second: Box::new(RestoredSplit::Pair {
                axis: RestoredSplitAxis::Rows,
                first: Box::new(RestoredSplit::Leaf(2)),
                second: Box::new(RestoredSplit::Leaf(1)),
                first_weight: 1,
                second_weight: 1,
            }),
            first_weight: 1,
            second_weight: 1,
        };
        assert_eq!(layouts, vec![(0, expected)]);
    }

    #[test]
    fn shell_split_layouts_collapse_chat_panes_without_dropping_shells() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggle")),
        );
        let restored = |new_tab| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: None,
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(0),
                new_tab,
                active_in_tab: false,
                active_tab: false,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            }))
        };
        update(&mut state, restored(false));
        update(&mut state, restored(false));
        let ids = state.terminal.tabs[0]
            .panes
            .iter()
            .map(|pane| pane.id)
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 3);
        state.terminal.tabs[0].splits = crate::layout::Splits::Pair {
            axis: crate::layout::SplitAxis::Columns,
            first: Box::new(crate::layout::Splits::Pane(ids[0])),
            second: Box::new(crate::layout::Splits::Pair {
                axis: crate::layout::SplitAxis::Rows,
                first: Box::new(crate::layout::Splits::Pane(ids[1])),
                second: Box::new(crate::layout::Splits::Pane(ids[2])),
                first_weight: 3,
                second_weight: 2,
            }),
            first_weight: 1,
            second_weight: 1,
        };

        let layouts = shell_split_layouts(&state.terminal);
        let expected = RestoredSplit::Pair {
            axis: RestoredSplitAxis::Rows,
            first: Box::new(RestoredSplit::Leaf(0)),
            second: Box::new(RestoredSplit::Leaf(1)),
            first_weight: 3,
            second_weight: 2,
        };
        assert_eq!(layouts, vec![(0, expected)]);
    }

    #[test]
    fn restored_shells_keep_the_active_pane_in_the_selected_tab() {
        let mut state = booted(100, 30);
        let restored = |tab, new_tab, active_in_tab, active_tab| {
            Action::Terminal(Msg::RestoreShell(RestoredShell {
                cwd: None,
                host: Some("builder".into()),
                label: None,
                manual_label: false,
                mux_session: None,
                mux_pane: None,
                tab: Some(tab),
                new_tab,
                active_in_tab,
                active_tab,
                tab_zoomed: false,
                scrollback_offset: 0,
                scrollback_rows: 0,
                scrollback_generation: 0,
                scrollback_anchor: Vec::new(),
                defer_layout: false,
            }))
        };
        update(&mut state, restored(0, true, false, true));
        update(&mut state, restored(0, false, true, true));
        update(&mut state, restored(1, true, true, false));
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.selectTab",
                "1",
            )),
        );

        assert_eq!(state.terminal.tab, 0);
        assert_eq!(state.terminal.tabs[0].active, 1);
    }

    #[test]
    fn vt100_cells_preserve_unicode_and_combining_content() {
        let mut parser = vt100::Parser::new(4, 20, 0);
        parser.process("e\u{301}🙂".as_bytes());
        assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), "e\u{301}");
        assert_eq!(parser.screen().cell(0, 1).unwrap().contents(), "🙂");
        assert!(parser.screen().cell(0, 1).unwrap().is_wide());
        assert!(parser.screen().cell(0, 2).unwrap().is_wide_continuation());

        let mut parser = vt100::Parser::new(4, 20, 0);
        let text = format!("e{}", "\u{301}".repeat(8));
        parser.process(text.as_bytes());
        assert_eq!(parser.screen().cell(0, 0).unwrap().contents(), text);
    }

    fn assert_plain_row(screen: &vt100::Screen, row: u16, expected: &str) {
        let (_, cols) = screen.size();
        let mut text = String::new();
        for col in 0..cols {
            let cell = screen.cell(row, col).unwrap();
            assert!(!cell.is_wide(), "row {row} col {col} is wide");
            assert!(
                !cell.is_wide_continuation(),
                "row {row} col {col} is a wide continuation"
            );
            text.push_str(if cell.has_contents() {
                cell.contents()
            } else {
                " "
            });
        }
        assert_eq!(text.trim_end(), expected);
    }

    #[test]
    fn ascii_overwrites_wide_and_combining_cells_cleanly() {
        let mut parser = vt100::Parser::new(2, 10, 0);
        parser.process("🙂🙂e\u{301}\u{302}\u{303}\u{304}\u{305}x\rabcdefgh".as_bytes());
        assert_plain_row(parser.screen(), 0, "abcdefgh");

        let mut parser = vt100::Parser::new(2, 10, 0);
        parser.process("🙂🙂🙂\x1b[2K\x1b[5Gz".as_bytes());
        assert_plain_row(parser.screen(), 0, "    z");

        let mut parser = vt100::Parser::new(2, 10, 0);
        parser.process("🙂🙂🙂\x1b[44m\x1b[2K\x1b[0m\rab".as_bytes());
        assert_plain_row(parser.screen(), 0, "ab");
        assert_eq!(
            parser.screen().cell(0, 2).unwrap().bgcolor(),
            vt100::Color::Idx(4)
        );
    }

    #[test]
    fn recycled_scrollback_rows_drop_wide_and_combining_cells() {
        let mut parser = vt100::Parser::new(2, 10, 2);
        let wide = format!("🙂🙂e{}x\r\n", "\u{301}".repeat(8));
        for _ in 0..3 {
            parser.process(wide.as_bytes());
        }
        for index in 0..8 {
            parser.process(format!("\x1b[3G{index}\r\n").as_bytes());
        }
        assert_plain_row(parser.screen(), 0, "  7");
        assert_plain_row(parser.screen(), 1, "");
        parser.screen_mut().set_scrollback(2);
        assert_plain_row(parser.screen(), 0, "  5");
        assert_plain_row(parser.screen(), 1, "  6");
    }

    #[test]
    fn a_shell_gets_cursor_position_reports_even_across_reads() {
        let mut state = booted(100, 30);
        let [
            Effect::Terminal(Operation::Spawn {
                pane, scrollback, ..
            }),
        ] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        assert_eq!(scrollback, super::SCROLLBACK);
        assert!(render(&state).contains("Terminal 1/1"));
        let output = |bytes: &[u8]| {
            Action::Terminal(Msg::Output {
                pane,
                len: bytes.len(),
                bytes: bytes.to_vec().into(),
            })
        };
        assert_eq!(
            update(&mut state, output(b"abc\x1b[6")),
            vec![Effect::Terminal(Operation::Acknowledge {
                pane,
                bytes: b"abc\x1b[6".to_vec().into(),
            })]
        );
        assert_eq!(
            update(&mut state, output(b"n")),
            vec![
                Effect::Terminal(Operation::Acknowledge {
                    pane,
                    bytes: b"n".to_vec().into(),
                }),
                Effect::Terminal(Operation::Write {
                    pane,
                    bytes: b"\x1b[1;4R".to_vec(),
                })
            ]
        );
        assert!(render(&state).contains("abc"));
        assert_eq!(
            press(&mut state, "ctrl+w"),
            vec![Effect::Terminal(Operation::Close(pane))]
        );
        assert!(!render(&state).contains("Terminal 1/1"));
    }

    #[test]
    fn nested_splits_focus_and_zoom_the_shell_that_receives_input() {
        let mut state = booted(120, 30);
        let [Effect::Terminal(Operation::Spawn { pane: left, .. })] =
            press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("expected the first shell");
        };
        let side_by_side = press(&mut state, "ctrl+alt+d");
        let Some(&Effect::Terminal(Operation::Spawn {
            pane: right, rows, ..
        })) = side_by_side.last()
        else {
            panic!("expected the right shell");
        };
        let stacked = press(&mut state, "ctrl+shift+d");
        assert!(
            !stacked
                .iter()
                .any(|e| matches!(e, Effect::Terminal(Operation::Spawn { .. })))
        );
        assert!(stacked.iter().any(|e| matches!(
            e,
            Effect::Terminal(Operation::Resize { pane, rows: shorter, .. })
                if *pane == right && *shorter < rows
        )));
        assert!(state.when_context().get("paneFocus"));
        assert!(render(&state).contains("New chat"));
        press(&mut state, "ctrl+alt+left");
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Terminal(Operation::Write {
                pane: left,
                bytes: b"x".to_vec()
            })]
        );
        assert!(press(&mut state, "ctrl+shift+z").iter().any(
            |e| matches!(e, Effect::Terminal(Operation::Resize { pane, .. }) if *pane == left)
        ));
        assert!(render(&state).contains("Zoomed"));
        press(&mut state, "ctrl+alt+right");
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Terminal(Operation::Write {
                pane: right,
                bytes: b"x".to_vec()
            })]
        );
    }

    #[test]
    fn exited_shells_keep_their_output_across_resizes() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: 15,
                bytes: b"finished output".to_vec().into(),
            }),
        );
        let before = state.terminal.tabs[state.terminal.tab].panes[0]
            .parser
            .as_ref()
            .map(|parser| (parser.screen().size(), parser.screen().contents()));
        update(&mut state, Action::Terminal(Msg::Exited(pane, Some(0))));
        update(&mut state, Action::Resize(60, 30));
        let after = state.terminal.tabs[state.terminal.tab].panes[0]
            .parser
            .as_ref()
            .map(|parser| (parser.screen().size(), parser.screen().contents()));
        assert_eq!(before, after);
    }

    #[test]
    fn background_shell_exit_reports_its_status() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggle")),
        );
        update(&mut state, Action::Terminal(Msg::Exited(pane, Some(17))));
        assert!(render(&state).contains("exited with status 17"));
    }

    #[test]
    fn mouse_events_encode_sgr_presses_releases_and_scrolls() {
        let mouse = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::CONTROL,
        };
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::Down(MouseButton::Left)),
                3,
                4,
                vt100::MouseProtocolMode::PressRelease,
                vt100::MouseProtocolEncoding::Sgr,
            ),
            Some(b"\x1b[<16;3;4M".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::Up(MouseButton::Left)),
                3,
                4,
                vt100::MouseProtocolMode::PressRelease,
                vt100::MouseProtocolEncoding::Sgr,
            ),
            Some(b"\x1b[<16;3;4m".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::ScrollUp),
                3,
                4,
                vt100::MouseProtocolMode::PressRelease,
                vt100::MouseProtocolEncoding::Sgr,
            ),
            Some(b"\x1b[<80;3;4M".to_vec())
        );
    }

    #[test]
    fn mouse_events_follow_the_negotiated_reporting_mode() {
        let mouse = |kind| MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::Drag(MouseButton::Left)),
                4,
                5,
                vt100::MouseProtocolMode::PressRelease,
                vt100::MouseProtocolEncoding::Default,
            ),
            None
        );
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::Drag(MouseButton::Left)),
                4,
                5,
                vt100::MouseProtocolMode::ButtonMotion,
                vt100::MouseProtocolEncoding::Default,
            ),
            Some(b"\x1b[M@$%".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::Up(MouseButton::Right)),
                4,
                5,
                vt100::MouseProtocolMode::PressRelease,
                vt100::MouseProtocolEncoding::Default,
            ),
            Some(b"\x1b[M#$%".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                mouse(MouseEventKind::Moved),
                4,
                5,
                vt100::MouseProtocolMode::AnyMotion,
                vt100::MouseProtocolEncoding::Default,
            ),
            Some(b"\x1b[MC$%".to_vec())
        );
    }

    #[test]
    fn default_mouse_encoding_uses_single_bytes_above_the_ascii_boundary() {
        let mouse = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            encode_mouse_event(
                mouse,
                100,
                5,
                vt100::MouseProtocolMode::Press,
                vt100::MouseProtocolEncoding::Default,
            ),
            Some(b"\x1b[M \x84%".to_vec())
        );
        assert_eq!(
            encode_mouse_event(
                mouse,
                100,
                5,
                vt100::MouseProtocolMode::Press,
                vt100::MouseProtocolEncoding::Utf8,
            ),
            Some(b"\x1b[M \xc2\x84%".to_vec())
        );
    }

    #[test]
    fn restored_mouse_modes_forward_mouse_scrolls_to_the_shell() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let modes = b"\x1b[?1003h\x1b[?1006h".to_vec();
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: modes,
                scrollback_complete: true,
            }),
        );
        let mouse = |kind| {
            Action::Mouse(MouseEvent {
                kind,
                column: 75,
                row: 15,
                modifiers: KeyModifiers::NONE,
            })
        };
        let effects = update(&mut state, mouse(MouseEventKind::ScrollUp));
        let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
            panic!("mouse scroll was not forwarded to the shell: {effects:?}");
        };
        assert_eq!(bytes, b"\x1b[<64;25;13M");
        let effects = update(&mut state, mouse(MouseEventKind::Moved));
        let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
            panic!("mouse motion was not forwarded to the shell: {effects:?}");
        };
        assert_eq!(bytes, b"\x1b[<35;25;13M");
    }

    #[test]
    fn restored_focus_reporting_forwards_window_focus_to_the_shell() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: b"\x1b[?1004h".to_vec(),
                scrollback_complete: true,
            }),
        );
        let effects = update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );
        let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
            panic!("reconnect did not synchronize shell focus: {effects:?}");
        };
        assert_eq!(bytes, b"\x1b[I");
        for (focused, expected) in [
            (false, b"\x1b[O".as_slice()),
            (true, b"\x1b[I".as_slice()),
            (false, b"\x1b[O".as_slice()),
        ] {
            let effects = update(&mut state, Action::Terminal(Msg::Focus(focused)));
            let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
                panic!("focus event was not forwarded to the shell: {effects:?}");
            };
            assert_eq!(bytes, expected);
        }
        let effects = update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );
        let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
            panic!("reconnect did not restore unfocused shell state: {effects:?}");
        };
        assert_eq!(bytes, b"\x1b[O");
    }

    #[test]
    fn enabling_focus_reporting_synchronizes_current_pane_focus() {
        let mut state = booted(120, 30);
        let first = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("first split shell did not spawn");
        let second = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("second split shell did not spawn");
        let enable = |pane| {
            Action::Terminal(Msg::Output {
                pane,
                len: 8,
                bytes: b"\x1b[?1004h".as_slice().into(),
            })
        };
        let effects = update(&mut state, enable(first));
        assert_eq!(writes(&effects), vec![(first, b"\x1b[O".to_vec())]);
        let effects = update(&mut state, enable(second));
        assert_eq!(writes(&effects), vec![(second, b"\x1b[I".to_vec())]);
    }

    #[test]
    fn shell_focus_reporting_follows_pane_focus_transitions() {
        let mut state = booted(120, 30);
        let first = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("first split shell did not spawn");
        let second = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("second split shell did not spawn");
        for pane in [first, second] {
            update(
                &mut state,
                Action::Terminal(Msg::Resync {
                    pane,
                    bytes: b"\x1b[?1004h".to_vec(),
                    scrollback_complete: true,
                }),
            );
        }

        let effects = update(&mut state, Action::Terminal(Msg::Activate(first)));
        assert_eq!(
            writes(&effects),
            vec![(second, b"\x1b[O".to_vec()), (first, b"\x1b[I".to_vec())]
        );
    }

    #[test]
    fn fresh_stream_titles_replace_stale_automatic_shell_labels() {
        let mut state = booted(160, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        state.terminal.by_id(pane).unwrap().label = Some("stale title".into());
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: b"\x1b]0;current title\x07".to_vec(),
                scrollback_complete: true,
            }),
        );
        let screen = render(&state);
        assert!(screen.contains("current title"), "{screen}");
        assert!(!screen.contains("stale title"), "{screen}");
    }

    #[test]
    fn moving_hyperlattice_focus_away_reports_shell_focus_loss() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: b"\x1b[?1004h".to_vec(),
                scrollback_complete: true,
            }),
        );
        let effects = update(&mut state, Action::Focus(crate::app::Focus::Composer));
        let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
            panic!("leaving the terminal did not report shell focus loss: {effects:?}");
        };
        assert_eq!(bytes, b"\x1b[O");
        let effects = update(&mut state, Action::Focus(crate::app::Focus::Terminal));
        let [Effect::Terminal(Operation::Write { ref bytes, .. })] = effects[..] else {
            panic!("returning to the terminal did not report shell focus: {effects:?}");
        };
        assert_eq!(bytes, b"\x1b[I");
    }

    #[test]
    fn focus_events_are_not_forwarded_without_shell_focus_reporting() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: Vec::new(),
                scrollback_complete: true,
            }),
        );
        assert!(update(&mut state, Action::Terminal(Msg::Focus(true))).is_empty());
    }

    #[test]
    fn terminal_scrollback_keys_page_and_jump_through_output() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let mut output = String::new();
        for index in 0..100 {
            output.push_str(&format!("line{index:03}\r\n"));
        }
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: output.len(),
                bytes: output.into_bytes().into(),
            }),
        );
        let offset = |state: &crate::app::AppState| {
            state.terminal.tabs[state.terminal.tab].panes[0]
                .parser
                .as_ref()
                .map(|parser| parser.screen().scrollback())
                .unwrap_or(0)
        };
        assert_eq!(offset(&state), 0);

        press(&mut state, "shift+pageup");
        let page_up = offset(&state);
        assert!(page_up > 0);
        press(&mut state, "shift+pagedown");
        assert!(offset(&state) < page_up);
        press(&mut state, "ctrl+shift+home");
        assert!(offset(&state) >= page_up);
        press(&mut state, "ctrl+shift+end");
        assert_eq!(offset(&state), 0);
        press(&mut state, "alt+shift+u");
        assert!(offset(&state) > 0);
        press(&mut state, "alt+shift+d");
        assert_eq!(offset(&state), 0);
    }

    #[test]
    fn scrollback_keys_pass_through_in_alternate_screen_apps() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: 8,
                bytes: b"\x1b[?1049h".to_vec().into(),
            }),
        );
        assert_eq!(
            press(&mut state, "shift+pageup"),
            vec![Effect::Terminal(Operation::Write {
                pane,
                bytes: b"\x1b[5~".to_vec(),
            })]
        );
    }

    #[test]
    fn searching_scrollback_scrolls_to_the_match() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let mut output = String::new();
        for index in 0..100 {
            output.push_str(&format!("line{index:03}\r\n"));
        }
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: output.len(),
                bytes: output.into_bytes().into(),
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Picked {
                tag: "search".into(),
                value: "line002".into(),
            }),
        );
        let offset = state.terminal.tabs[state.terminal.tab].panes[0]
            .parser
            .as_ref()
            .map(|parser| parser.screen().scrollback());
        assert!(offset.unwrap_or(0) > 0);
    }

    #[test]
    fn repeating_scrollback_search_steps_to_older_matches() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let mut output = String::from("needle-first\r\n");
        for index in 0..60 {
            output.push_str(&format!("filler{index}\r\n"));
        }
        output.push_str("needle-second\r\n");
        for index in 0..10 {
            output.push_str(&format!("tail{index}\r\n"));
        }
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: output.len(),
                bytes: output.into_bytes().into(),
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Picked {
                tag: "search".into(),
                value: "needle".into(),
            }),
        );
        let first = state.terminal.tabs[state.terminal.tab].panes[0]
            .parser
            .as_ref()
            .map(|parser| parser.screen().scrollback())
            .unwrap_or(0);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.searchAgain")),
        );
        let second = state.terminal.tabs[state.terminal.tab].panes[0]
            .parser
            .as_ref()
            .map(|parser| parser.screen().scrollback())
            .unwrap_or(0);
        assert!(second > first, "first {first}, repeated {second}");
    }

    #[test]
    fn scrollback_search_matches_wrapped_text() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 10, 20, Replies::default());
        parser.process(b"12345678needle\r\n");
        assert!(search_scrollback(&mut parser, "needle"));
    }

    #[test]
    fn scrollback_search_keeps_matches_inside_wrapped_output_visible() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 10, 200, Replies::default());
        parser.process(b"needleaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\r\n");
        for _ in 0..20 {
            parser.process(b"filler\r\n");
        }
        assert!(search_scrollback(&mut parser, "needle"));
        assert!(
            parser
                .screen()
                .rows(0, 10)
                .any(|row| row.contains("needle"))
        );
    }

    #[test]
    fn scrollback_search_from_an_old_viewport_does_not_jump_to_newer_output() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 40, 200, Replies::default());
        parser.process(b"needle-old\r\n");
        for _ in 0..30 {
            parser.process(b"filler\r\n");
        }
        parser.process(b"needle-new\r\n");
        for _ in 0..30 {
            parser.process(b"filler\r\n");
        }
        parser.screen_mut().set_scrollback(usize::MAX);
        assert!(search_scrollback(&mut parser, "needle"));
        let visible = parser.screen().rows(0, 40).collect::<Vec<_>>().join("\n");
        assert!(visible.contains("needle-old"), "{visible}");
        assert!(!visible.contains("needle-new"), "{visible}");
    }

    #[test]
    fn scrollback_search_does_not_report_matches_ending_below_the_search_range() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 10, 200, Replies::default());
        let mut long = "a".repeat(38);
        long.push_str("needle");
        long.push_str(&"a".repeat(100));
        parser.process(long.as_bytes());
        parser.process(b"\r\n");
        for _ in 0..20 {
            parser.process(b"filler\r\n");
        }
        parser.screen_mut().set_scrollback(usize::MAX);
        let furthest = parser.screen().scrollback();
        let mut found = false;
        for offset in 0..=furthest {
            parser.screen_mut().set_scrollback(offset);
            if search_scrollback(&mut parser, "needle") {
                found = true;
                let visible = parser.screen().rows(0, 10).collect::<String>();
                assert!(visible.contains("needle"), "offset {offset}: {visible}");
            }
        }
        assert!(found);
    }

    #[test]
    fn scrollback_search_includes_overlapping_matches() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 1, 200, Replies::default());
        parser.process(b"ababa\r\n");
        for _ in 0..20 {
            parser.process(b"filler\r\n");
        }
        parser.screen_mut().set_scrollback(usize::MAX);
        let furthest = parser.screen().scrollback();
        parser.screen_mut().set_scrollback(0);
        assert!(search_scrollback(&mut parser, "aba"));
        assert_eq!(parser.screen().scrollback(), furthest - 2);
    }

    #[test]
    fn scrollback_search_matches_sigma_variants() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 10, 20, Replies::default());
        parser.process("ς".as_bytes());
        assert!(search_scrollback(&mut parser, "σ"));
    }

    #[test]
    fn scrollback_search_does_not_invent_text_after_narrowing() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 10, 20, Replies::default());
        let mut output = String::from("abcdefghijK\r\n");
        for index in 0..10 {
            output.push_str(&format!(" filler{index}\r\n"));
        }
        parser.process(output.as_bytes());
        parser.screen_mut().set_size(3, 5);
        assert!(!search_scrollback(&mut parser, "abcdefghijK"));
        assert!(!search_scrollback(&mut parser, "eK"));
        assert!(!search_scrollback(&mut parser, "fghijK"));
    }

    #[test]
    fn scrollback_search_preserves_wrapped_text_after_widening() {
        let mut parser = vt100::Parser::new_with_callbacks(3, 5, 20, Replies::default());
        let mut output = String::from("abcdeX\r\n");
        for index in 0..10 {
            output.push_str(&format!(" filler{index}\r\n"));
        }
        parser.process(output.as_bytes());
        parser.screen_mut().set_size(3, 10);
        assert!(search_scrollback(&mut parser, "abcdeX"));
    }

    #[test]
    fn widening_a_shell_reuses_scrollback_rows_at_the_new_width() {
        let mut parser = vt100::Parser::new_with_callbacks(2, 5, 1, Replies::default());
        for _ in 0..10 {
            parser.process(b"abcde\r\n");
        }
        parser.screen_mut().set_size(2, 10);
        for _ in 0..4 {
            parser.process(b"0123456789\r\n");
        }
        assert!(
            parser
                .screen()
                .rows(0, 10)
                .any(|row| row.contains("0123456789"))
        );
    }

    #[test]
    fn copying_a_shell_copies_its_visible_text() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: 7,
                bytes: b"copy me".to_vec().into(),
            }),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copy")),
        );
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::CopyText(text) if text.contains("copy me"))),
            "{effects:?}"
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.close")),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copy")),
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::CopyText(_))),
            "{effects:?}"
        );
    }

    #[test]
    fn newline_overflow_moves_rows_into_scrollback() {
        let mut parser = vt100::Parser::new(5, 20, 100);
        parser.process(
            b"old-one
old-two
",
        );
        parser.process(&[b'\n'; 8]);
        let screen = parser.screen();
        let rows: Vec<String> = (0..screen.scrollback_rows())
            .filter_map(|row| {
                let mut text = String::new();
                screen.write_scrollback_row_contents(&mut text, row, 0, 20);
                (!text.trim().is_empty()).then_some(text)
            })
            .collect();
        assert!(rows.iter().any(|row| row.contains("old-one")), "{rows:?}");
        assert!(rows.iter().any(|row| row.contains("old-two")), "{rows:?}");
    }

    #[test]
    fn partial_resync_preserves_previous_terminal_text_as_scrollback() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let mut output = String::from("oldest-resync-row\r\n");
        for index in 0..60 {
            output.push_str(&format!("resync-filler{index}\r\n"));
        }
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: output.len(),
                bytes: output.into_bytes().into(),
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: b"new-baseline\r\n".to_vec(),
                scrollback_complete: false,
            }),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copyAll")),
        );
        let all = effects.iter().find_map(|effect| match effect {
            Effect::CopyText(text) => Some(text),
            _ => None,
        });
        assert!(
            all.is_some_and(
                |text| text.contains("oldest-resync-row") && text.contains("new-baseline")
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn complete_resync_replaces_previous_terminal_text() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let mut output = String::from("stale-resync-row\r\n");
        for index in 0..60 {
            output.push_str(&format!("stale-filler{index}\r\n"));
        }
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: output.len(),
                bytes: output.into_bytes().into(),
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Resync {
                pane,
                bytes: b"new-complete-baseline\r\n".to_vec(),
                scrollback_complete: true,
            }),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copyAll")),
        );
        let all = effects.iter().find_map(|effect| match effect {
            Effect::CopyText(text) => Some(text),
            _ => None,
        });
        assert!(
            all.is_some_and(|text| {
                text.contains("new-complete-baseline") && !text.contains("stale-resync-row")
            }),
            "{effects:?}"
        );
    }

    #[test]
    fn copying_all_shell_text_includes_scrollback() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let mut output = String::from("oldest-copy-row\r\n");
        for index in 0..100 {
            output.push_str(&format!("filler{index}\r\n"));
        }
        output.push_str("newest-copy-row\r\n");
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: output.len(),
                bytes: output.into_bytes().into(),
            }),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copy")),
        );
        let visible = effects.iter().find_map(|effect| match effect {
            Effect::CopyText(text) => Some(text),
            _ => None,
        });
        assert!(visible.is_some_and(|text| !text.contains("oldest-copy-row")));
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copyAll")),
        );
        let all = effects.iter().find_map(|effect| match effect {
            Effect::CopyText(text) => Some(text),
            _ => None,
        });
        assert!(
            all.is_some_and(
                |text| text.contains("oldest-copy-row") && text.contains("newest-copy-row")
            ),
            "{effects:?}"
        );
    }

    #[test]
    fn clearing_a_shell_discards_visible_text_and_scrollback() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: 8,
                bytes: b"clear me".to_vec().into(),
            }),
        );
        let cursor_before = state.terminal.tabs[state.terminal.tab]
            .panes
            .iter()
            .find(|terminal_pane| terminal_pane.id == pane)
            .and_then(|terminal_pane| terminal_pane.parser.as_ref())
            .map(|parser| parser.screen().cursor_position());
        press(&mut state, "alt+shift+k");
        let cursor_after = state.terminal.tabs[state.terminal.tab]
            .panes
            .iter()
            .find(|terminal_pane| terminal_pane.id == pane)
            .and_then(|terminal_pane| terminal_pane.parser.as_ref())
            .map(|parser| parser.screen().cursor_position());
        assert_eq!(cursor_after, cursor_before);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copy")),
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::CopyText(_))),
            "{effects:?}"
        );
    }

    #[test]
    fn clearing_a_shell_preserves_terminal_input_modes() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let modes = b"\x1b[?1h\x1b[?2004h\x1b[?1000h\x1b[?7l\x1b[4h\x1b[20h".to_vec();
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: modes.len(),
                bytes: modes.into(),
            }),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.clear")),
        );
        let parser = state.terminal.tabs[state.terminal.tab]
            .panes
            .iter()
            .find(|terminal_pane| terminal_pane.id == pane)
            .and_then(|terminal_pane| terminal_pane.parser.as_ref())
            .expect("shell parser missing");
        assert!(parser.screen().application_cursor());
        assert!(parser.screen().bracketed_paste());
        assert_eq!(
            parser.screen().mouse_protocol_mode(),
            vt100::MouseProtocolMode::PressRelease
        );
        assert!(!parser.screen().autowrap());
        assert!(parser.screen().insert_mode());
        assert!(parser.screen().newline_mode());
    }

    #[test]
    fn clearing_a_closed_terminal_leaves_its_output_alone() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: 7,
                bytes: b"keep me".to_vec().into(),
            }),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggle")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.clear")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggle")),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copy")),
        );
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::CopyText(text) if text.contains("keep me"))),
            "{effects:?}"
        );
    }

    #[test]
    fn copying_a_shell_preserves_wrapped_lines() {
        let mut state = booted(100, 30);
        let [Effect::Terminal(Operation::Spawn { pane, .. })] = press(&mut state, "ctrl+alt+d")[..]
        else {
            panic!("splitting with a shell did not spawn one");
        };
        let wrapped = "x".repeat(180);
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                len: 9 + wrapped.len(),
                bytes: format!("copy me\r\n{wrapped}").into_bytes().into(),
            }),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copy")),
        );
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::CopyText(text) if text == &format!("copy me\n{wrapped}"))),
            "{effects:?}"
        );
    }

    #[test]
    fn stop_all_closes_shells_but_keeps_chat_panes() {
        let mut state = booted(120, 30);
        let first = press(&mut state, "ctrl+alt+d");
        let second = press(&mut state, "ctrl+alt+d");
        let shells: Vec<PaneId> = first
            .iter()
            .chain(&second)
            .filter_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .collect();
        assert_eq!(shells.len(), 2, "{first:?} {second:?}");
        press(&mut state, "ctrl+shift+d");
        let chats = state.terminal.tabs[state.terminal.tab]
            .panes
            .iter()
            .filter(|pane| pane.kind == PaneKind::Chat)
            .count();
        assert!(chats > 0);

        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.stopAll")),
        );
        let closed: Vec<PaneId> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Terminal(Operation::Close(pane)) => Some(*pane),
                _ => None,
            })
            .collect();
        for shell in shells {
            assert!(closed.contains(&shell), "{closed:?}");
        }
        assert_eq!(closed.len(), 2, "{closed:?}");
        let tab = &state.terminal.tabs[state.terminal.tab];
        assert_eq!(tab.panes.len(), chats);
        assert!(tab.panes.iter().all(|pane| pane.kind == PaneKind::Chat));
        assert!(state.terminal.open);
    }

    #[test]
    fn scrollback_is_budgeted_across_dense_terminal_grids() {
        assert_eq!(super::scrollback_for_panes(1), super::SCROLLBACK);
        assert_eq!(super::scrollback_for_panes(8), super::SCROLLBACK);
        assert_eq!(super::scrollback_for_panes(32), 512);
        assert_eq!(super::scrollback_for_panes(1024), 16);
    }

    #[test]
    fn dense_grids_fit_the_available_terminal_space() {
        let area = ratatui::layout::Rect::new(0, 0, 64, 32);
        assert_eq!(super::pane_capacity(area), 15);
        assert_eq!(super::fitted_grid_columns(12, area), 3);

        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg("terminal.grid", "12")),
        );
        let tab = &state.terminal.tabs[state.terminal.tab];
        assert_eq!(tab.panes.len(), 12);
        let screen = render(&state);
        assert!(screen.contains("[12] New chat"), "{screen}");
    }

    #[test]
    fn the_grid_opens_hyperlattice_panes_and_sync_input_reaches_only_shells() {
        let mut state = booted(160, 34);
        press(&mut state, "ctrl+shift+g");
        assert!(render(&state).contains("Type any count"));
        type_text(&mut state, "4");
        let effects = press(&mut state, "enter");
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Terminal(Operation::Spawn { .. })))
        );
        assert!(state.layout.chat_shown);
        assert_eq!(
            state.layout.terminal_dock,
            crate::layout::TerminalDock::Right
        );
        let screen = render(&state);
        for pane in 1..=4 {
            assert!(screen.contains(&format!("[{pane}] New chat")), "{screen}");
        }
        assert!(!screen.contains("Shell 1"));
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg("terminal.grid", "2")),
        );
        let screen = render(&state);
        assert!(screen.contains("[2] New chat") && !screen.contains("[3]"));
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg("terminal.grid", "4")),
        );

        press(&mut state, "ctrl+shift+b");
        assert!(!state.layout.chat_shown);
        assert!(render(&state).contains("+ Chat"));
        assert!(state.when_context().get("paneFocus"));

        let spawned = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let [Effect::Terminal(Operation::Spawn { pane: shell, .. })] = spawned[..] else {
            panic!("splitting with a shell did not spawn one: {spawned:?}");
        };
        press(&mut state, "ctrl+alt+s");
        assert!(render(&state).contains("SYNC"));
        assert_eq!(
            press(&mut state, "z"),
            vec![Effect::Terminal(Operation::Write {
                pane: shell,
                bytes: b"z".to_vec()
            })]
        );

        press(&mut state, "ctrl+shift+b");
        assert!(state.layout.chat_shown);
        assert!(render(&state).contains("Ask Codex work anything"));
    }

    fn spawn_shell(state: &mut crate::app::AppState) -> PaneId {
        let effects = update(
            state,
            Action::Command(crate::commands::Command::new("terminal.spawn")),
        );
        effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .unwrap_or_else(|| panic!("spawn did not start a shell: {effects:?}"))
    }

    fn writes(effects: &[Effect]) -> Vec<(PaneId, Vec<u8>)> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Terminal(Operation::Write { pane, bytes }) => Some((*pane, bytes.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn orchestrator_shell_fans_input_out_and_broadcast_skips_it_across_tabs() {
        let mut state = booted(160, 34);
        let orchestrator = spawn_shell(&mut state);
        let worker = spawn_shell(&mut state);
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.orchestrate",
                "1",
            )),
        );
        assert_eq!(
            writes(&press(&mut state, "x")),
            vec![(worker, b"x".to_vec())]
        );
        assert!(render(&state).contains("orchestrator"));

        let new_tab = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.newShell")),
        );
        let other_tab_worker = new_tab
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("new shell tab did not spawn");
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.broadcast",
                "echo hi",
            )),
        );
        let write_batch = writes(&effects);
        assert!(
            write_batch
                .iter()
                .any(|(pane, bytes)| *pane == worker && bytes == b"echo hi\r"),
            "{write_batch:?}"
        );
        assert!(
            write_batch
                .iter()
                .any(|(pane, bytes)| *pane == other_tab_worker && bytes == b"echo hi\r"),
            "{write_batch:?}"
        );
        assert!(
            !write_batch.iter().any(|(pane, _)| *pane == orchestrator),
            "{write_batch:?}"
        );

        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.orchestrate",
                "off",
            )),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.broadcast",
                "echo all",
            )),
        );
        let panes: Vec<_> = writes(&effects).into_iter().map(|(pane, _)| pane).collect();
        for shell in [orchestrator, worker, other_tab_worker] {
            assert!(panes.contains(&shell), "{panes:?}");
        }
    }

    #[test]
    fn broadcast_reaches_shells_created_by_nested_splits() {
        let mut state = booted(160, 34);
        let first = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("first split shell did not spawn");
        let second = press(&mut state, "ctrl+alt+d")
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("second split shell did not spawn");
        press(&mut state, "ctrl+shift+d");
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.broadcast",
                "printf ok",
            )),
        );
        let panes: Vec<_> = writes(&effects).into_iter().map(|(pane, _)| pane).collect();
        assert!(panes.contains(&first), "{panes:?}");
        assert!(panes.contains(&second), "{panes:?}");
    }

    #[test]
    fn spawn_target_parses_remote_node_and_command() {
        assert_eq!(
            parse_spawn_target(Some("--node builder htop -s cpu")).unwrap(),
            (
                Some("builder".into()),
                Vec::new(),
                Some("htop -s cpu".into())
            )
        );
        assert_eq!(
            parse_spawn_target(Some("--node=builder")).unwrap(),
            (Some("builder".into()), Vec::new(), None)
        );
        assert_eq!(parse_spawn_target(None).unwrap(), (None, Vec::new(), None));
        assert_eq!(
            parse_spawn_target(Some(
                "--node auto --require tag:linux --require=repo:hyperlattice cargo test"
            ))
            .unwrap(),
            (
                Some("auto".into()),
                vec!["tag:linux".into(), "repo:hyperlattice".into()],
                Some("cargo test".into())
            )
        );
        assert!(parse_spawn_target(Some("--node")).is_err());
        assert!(parse_spawn_target(Some("--node auto --require gpu")).is_err());
        assert!(parse_spawn_target(Some("--node builder --require tag:linux")).is_err());
    }

    #[test]
    fn attach_target_requires_a_host_and_accepts_optional_targets() {
        assert_eq!(
            parse_attach_target(Some("builder 7f3a")).unwrap(),
            ("builder".to_owned(), "7f3a".to_owned())
        );
        assert_eq!(
            parse_attach_target(Some("builder 7f3a/a1b2")).unwrap(),
            ("builder".to_owned(), "7f3a/a1b2".to_owned())
        );
        assert!(parse_attach_target(None).is_err());
        assert_eq!(
            parse_attach_target(Some("builder")).unwrap(),
            ("builder".to_owned(), String::new())
        );
        assert!(parse_attach_target(Some("builder 7f3a extra")).is_err());
    }

    #[test]
    fn remote_attach_without_arguments_opens_an_input_picker() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.attach")),
        );
        assert!(
            crate::picker::captures_input(&state.picker),
            "remote attach did not open a picker: {effects:?}"
        );
    }

    #[test]
    fn cached_remote_sessions_fill_the_attach_picker() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Terminal(Msg::RemoteSessions(vec![
                super::RemoteSessionChoice {
                    host: "builder".into(),
                    session: "7f3a".into(),
                    pane: None,
                    label: Some("build".into()),
                    panes: 2,
                    age_seconds: Some(0),
                    online: true,
                },
                super::RemoteSessionChoice {
                    host: "builder".into(),
                    session: "7f3a".into(),
                    pane: Some("a1b2".into()),
                    label: Some("build".into()),
                    panes: 2,
                    age_seconds: Some(0),
                    online: false,
                },
            ])),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.attach")),
        );
        let rendered = render(&state);
        assert!(rendered.contains("builder:7f3a"), "{rendered}");
        assert!(rendered.contains("builder:7f3a/a1b2"), "{rendered}");
        assert!(rendered.contains("2 panes"), "{rendered}");
        assert!(rendered.contains("offline"), "{rendered}");
    }

    #[test]
    fn remote_attach_carries_encoded_target_and_shows_the_host_badge() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.attach",
                "builder 7f3a",
            )),
        );
        let host = effects.iter().find_map(|effect| match effect {
            Effect::Terminal(Operation::Spawn { host, .. }) => Some(host.clone()),
            _ => None,
        });
        assert_eq!(host, Some(Some("builder@7f3a".to_owned())), "{effects:?}");
        let rendered = render(&state);
        assert!(rendered.contains("[builder]"), "{rendered}");
        assert!(!rendered.contains("[builder@7f3a]"), "{rendered}");
        assert!(matches!(
            state.terminal.tabs[0].panes[0].connection,
            PaneConnection::Connecting
        ));
    }

    #[test]
    fn remote_spawn_carries_host_command_and_connection_badge() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node builder echo hi",
            )),
        );
        let spawn = effects.iter().find_map(|effect| match effect {
            Effect::Terminal(Operation::Spawn { pane, host, .. }) => Some((*pane, host.clone())),
            _ => None,
        });
        assert_eq!(
            spawn.map(|(_, host)| host),
            Some(Some("builder".to_owned())),
            "{effects:?}"
        );
        assert!(
            writes(&effects)
                .iter()
                .any(|(_, bytes)| bytes == b"echo hi\r"),
            "{effects:?}"
        );
        let rendered = render(&state);
        assert!(rendered.contains("[builder]"), "{rendered}");
        assert!(rendered.contains("connecting"), "{rendered}");
    }

    #[test]
    fn auto_selected_remote_host_updates_the_host_badge() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node auto echo hi",
            )),
        );
        let pane = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("shell spawn");
        assert!(render(&state).contains("[auto]"));
        update(
            &mut state,
            Action::Terminal(Msg::Host {
                pane,
                host: "local".into(),
            }),
        );
        let rendered = render(&state);
        assert!(rendered.contains("[local]"), "{rendered}");
        assert!(!rendered.contains("[auto]"), "{rendered}");
    }

    #[test]
    fn automatic_remote_titles_do_not_replace_manual_labels() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.spawn")),
        );
        let pane = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("shell spawn");
        update(
            &mut state,
            Action::Terminal(Msg::Label {
                pane,
                label: "remote editor".into(),
            }),
        );
        assert!(render(&state).contains("remote editor"));
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.renamePane",
                "chosen name",
            )),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Label {
                pane,
                label: "new remote title".into(),
            }),
        );
        let rendered = render(&state);
        assert!(rendered.contains("chosen name"), "{rendered}");
        assert!(!rendered.contains("new remote title"), "{rendered}");
    }

    #[test]
    fn live_remote_shell_latency_is_visible() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node builder",
            )),
        );
        let pane = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("remote shell spawn");
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Live,
            }),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Latency {
                pane,
                latency_ms: 42,
            }),
        );
        let rendered = render(&state);
        assert!(rendered.contains("42ms"), "{rendered}");
    }

    #[test]
    fn resyncing_remote_shell_state_is_visible() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node builder",
            )),
        );
        let pane = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("remote shell spawn");
        update(
            &mut state,
            Action::Terminal(Msg::Connection {
                pane,
                connection: PaneConnection::Syncing,
            }),
        );
        let rendered = render(&state);
        assert!(rendered.contains("resyncing"), "{rendered}");
    }

    #[test]
    fn mixed_grids_distinguish_local_and_remote_host_badges() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.spawn")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node builder",
            )),
        );
        let rendered = render(&state);
        assert!(rendered.contains("[local]"), "{rendered}");
        assert!(rendered.contains("[builder]"), "{rendered}");
    }

    #[test]
    fn local_only_grids_do_not_waste_header_space_on_host_badges() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.spawn")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.spawn")),
        );
        assert!(!render(&state).contains("[local]"));
    }

    #[test]
    fn splitting_a_remote_shell_inherits_its_host() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node builder",
            )),
        );
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let hosts: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { host, .. }) => Some(host.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(hosts, vec![Some("builder".to_owned())], "{effects:?}");
    }

    #[test]
    fn spawn_is_not_capped_by_the_visible_grid_capacity() {
        let mut state = booted(100, 30);
        for _ in 0..30 {
            update(
                &mut state,
                Action::Command(crate::commands::Command::new("terminal.spawn")),
            );
        }
        let tab = &state.terminal.tabs[state.terminal.tab];
        assert_eq!(tab.panes.len(), 30);
        assert!(tab.panes.iter().all(|pane| pane.kind == PaneKind::Shell));
    }

    #[test]
    fn a_chat_orchestrator_fans_prompts_out_and_each_pane_keeps_its_own_model() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg("terminal.grid", "3")),
        );
        let sessions: Vec<_> = state
            .model
            .sessions()
            .map(|session| session.id)
            .take(3)
            .collect();
        assert_eq!(sessions.len(), 3);
        {
            let tab = &mut state.terminal.tabs[state.terminal.tab];
            for (pane, session) in tab.panes.iter_mut().zip(sessions.iter().copied()) {
                pane.session = Some(session);
            }
        }
        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.orchestrate",
                "1",
            )),
        );
        let effects = update(
            &mut state,
            Action::SubmitPrompt {
                session: sessions[0],
                text: "compare approaches".into(),
                attachments: Vec::new(),
            },
        );
        let mut prompted: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Engine(EngineCommand::Prompt { session, .. }) => Some(*session),
                _ => None,
            })
            .collect();
        prompted.sort();
        let mut expected = sessions.clone();
        expected.sort();
        assert_eq!(prompted, expected);

        update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.focusPane",
                "2",
            )),
        );
        type_text(&mut state, "/model codex-small");
        let effects = press(&mut state, "enter");
        assert!(
            effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session: sessions[1],
                setting: hl_core::SessionSetting::Model("codex-small".into()),
            })),
            "{effects:?}"
        );
        assert!(
            !effects.contains(&Effect::Engine(EngineCommand::SetSessionConfig {
                session: sessions[0],
                setting: hl_core::SessionSetting::Model("codex-small".into()),
            }))
        );
    }

    #[test]
    fn scrollback_length_can_be_trimmed_for_dense_grids() {
        let mut parser = vt100::Parser::new(2, 10, 20);
        for row in 0..20 {
            parser.process(format!("row {row}\r\n").as_bytes());
        }
        parser.screen_mut().set_scrollback_len(3);
        parser.screen_mut().set_scrollback(usize::MAX);
        assert_eq!(parser.screen().scrollback(), 3);
    }

    fn rss_bytes() -> Option<usize> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let kb = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:")?.split_whitespace().next())?
            .parse::<usize>()
            .ok()?;
        Some(kb * 1024)
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_scrollback_search_profile() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 2_000, Replies::default());
        for index in 0..2_100 {
            parser.process(
                format!("ordinary filler output row {index} with terminal text\r\n").as_bytes(),
            );
        }
        parser.process(b"a needle near the oldest retained row\r\n");
        for index in 0..1_000 {
            parser.process(format!("later filler output row {index}\r\n").as_bytes());
        }
        let start = std::time::Instant::now();
        let iterations = 20;
        for _ in 0..iterations {
            parser.screen_mut().set_scrollback(0);
            assert!(super::search_scrollback(&mut parser, "needle"));
        }
        let elapsed = start.elapsed();
        println!(
            "scrollback-search: {:.2} searches/s ({iterations} searches in {elapsed:?})",
            iterations as f64 / elapsed.as_secs_f64()
        );
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_terminal_parse_profile() {
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 200, Replies::default());
        let line = b"ordinary agent output with enough text to fill a terminal row 123456789\r\n";
        let mut chunk = Vec::new();
        for _ in 0..1024 {
            chunk.extend_from_slice(line);
        }
        for _ in 0..2048 {
            parser.process(&chunk);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_terminal_parse_render_spawn_and_memory() {
        let start = std::time::Instant::now();
        let mut parser = vt100::Parser::new_with_callbacks(24, 80, 200, Replies::default());
        let line = b"ordinary agent output with enough text to fill a terminal row 123456789\r\n";
        let mut chunk = Vec::new();
        for _ in 0..1024 {
            chunk.extend_from_slice(line);
        }
        for _ in 0..32 {
            parser.process(&chunk);
        }
        let parsed_bytes = chunk.len() * 32;
        let parse_elapsed = start.elapsed();
        println!(
            "parse: {:.2} MB/s ({parsed_bytes} bytes in {parse_elapsed:?})",
            parsed_bytes as f64 / parse_elapsed.as_secs_f64() / 1_000_000.0
        );

        let area = ratatui::layout::Rect::new(0, 0, 80, 24);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let start = std::time::Instant::now();
        let frames = 1000;
        for _ in 0..frames {
            super::render_screen(
                parser.screen(),
                area,
                &mut buffer,
                true,
                ratatui::style::Style::default(),
                None,
            );
        }
        let render_elapsed = start.elapsed();
        println!(
            "render: {:.2} fps ({frames} 80x24 frames in {render_elapsed:?})",
            frames as f64 / render_elapsed.as_secs_f64()
        );

        let before = rss_bytes();
        let mut parsers = Vec::new();
        for _ in 0..64 {
            let mut parser = vt100::Parser::new_with_callbacks(
                24,
                80,
                super::scrollback_for_panes(1024),
                Replies::default(),
            );
            for _ in 0..4 {
                parser.process(&chunk);
            }
            parsers.push(parser);
        }
        let after = rss_bytes();
        println!(
            "memory: {:?} total RSS delta for 64 80x24 adaptive-scrollback parsers ({:?}/pane), len {}",
            before
                .zip(after)
                .map(|(before, after)| after.saturating_sub(before)),
            before
                .zip(after)
                .map(|(before, after)| after.saturating_sub(before) / 64),
            parsers.len()
        );

        let mut state = booted(160, 34);
        let rss_before = rss_bytes();
        let start = std::time::Instant::now();
        let spawns = 160;
        for _ in 0..spawns {
            update(
                &mut state,
                Action::Command(crate::commands::Command::new("terminal.spawn")),
            );
        }
        let spawn_elapsed = start.elapsed();
        let rss_after = rss_bytes();
        println!(
            "spawn: {:.2} spawns/s ({spawns} in {spawn_elapsed:?}), RSS delta {:?}",
            spawns as f64 / spawn_elapsed.as_secs_f64(),
            rss_before
                .zip(rss_after)
                .map(|(before, after)| after.saturating_sub(before))
        );

        let panes = (1..=2000)
            .map(|id| super::Pane {
                id: PaneId::from_number(id),
                kind: PaneKind::Shell,
                session: None,
                label: None,
                manual_label: false,
                cwd: None,
                parser: None,
                agent: None,
                last_agent_scan: None,
                defer_layout: false,
                host: None,
                requirements: Vec::new(),
                mux_session: None,
                mux_pane: None,
                restore_scrollback_offset: None,
                scrollback_replay_complete: false,
                connection: PaneConnection::Local,
                latency_ms: None,
                scrollback: 0,
                ended: false,
                pending_input: Vec::new(),
                search_query: None,
                search_match: None,
            })
            .collect::<Vec<_>>();
        let ids = panes.iter().map(|pane| pane.id).collect::<Vec<_>>();
        let mut terminal_state = super::State {
            open: true,
            side_chat_width: None,
            dragging: false,
            split_drag: None,
            broadcast: false,
            window_focused: true,
            surface_focused: false,
            remote_sessions: Vec::new(),
            remote_machines: Vec::new(),
            collapsed_machines: std::collections::HashSet::new(),
            rail_open: false,
            tab_bar_bottom: false,
            distinct_symbols: false,
            mode: super::modes::TerminalMode::Normal,
            mouse_selection: None,
            last_click: None,
            last_tab_click: None,
            hovered_link: None,
            context_menu: None,
            goto: None,
            machines_modal: None,
            popup: None,
            last_rail_hits: std::cell::RefCell::new(Vec::new()),
            last_nav_actions: std::cell::RefCell::new(Vec::new()),
            last_tab_hits: std::cell::RefCell::new(Vec::new()),
            tabs: vec![super::Tab {
                name: None,
                panes,
                active: 0,
                splits: crate::layout::Splits::grid(&ids).unwrap(),
                zoomed: false,
                orchestrator: None,
            }],
            tab: 0,
            next_id: 2001,
        };
        let area = ratatui::layout::Rect::new(0, 0, 160, 34);
        let start = std::time::Instant::now();
        let syncs = 20;
        for _ in 0..syncs {
            super::sync_layout(
                &mut terminal_state,
                Some(area),
                crate::layout::TerminalDock::Right,
                true,
            );
        }
        let sync_elapsed = start.elapsed();
        println!(
            "dense-sync: {:.2} syncs/s ({syncs} syncs with 2000 logical panes in {sync_elapsed:?})",
            syncs as f64 / sync_elapsed.as_secs_f64()
        );

        let backend = ratatui::backend::TestBackend::new(160, 34);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let start = std::time::Instant::now();
        let frames = 100;
        for _ in 0..frames {
            terminal
                .draw(|frame| crate::app::view(&state, frame))
                .unwrap();
        }
        let dense_elapsed = start.elapsed();
        println!(
            "dense-render: {:.2} fps ({frames} frames with {spawns} logical panes in {dense_elapsed:?})",
            frames as f64 / dense_elapsed.as_secs_f64()
        );
    }

    #[test]
    fn auto_host_resolution_restores_local_badge_state() {
        let mut state = booted(160, 34);
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::with_arg(
                "terminal.spawn",
                "--node auto",
            )),
        );
        let pane = effects.iter().find_map(|effect| match effect {
            Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
            _ => None,
        });
        let pane = pane.expect("spawn effect missing");
        assert!(render(&state).contains("[auto]"));
        update(
            &mut state,
            Action::Terminal(Msg::HostResolved { pane, host: None }),
        );
        let rendered = render(&state);
        assert!(!rendered.contains("[auto]"), "{rendered}");
        assert!(!rendered.contains("connecting"), "{rendered}");
    }

    #[test]
    fn terminal_prefix_mode_navigates_splits_tabs_and_sends_literal_ctrl_b() {
        let mut state = booted(160, 34);
        let spawned = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let first_pane = spawned
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("first shell did not spawn");

        // Ctrl+B enters Prefix mode and replaces the tab bar with the contextual PREFIX mode bar
        press(&mut state, "ctrl+b");
        assert_eq!(state.terminal.mode, super::modes::TerminalMode::Prefix);
        assert!(render(&state).contains("PREFIX"));

        // Ctrl+B again sends literal 0x02 to the active PTY and exits Prefix mode
        let effects = press(&mut state, "ctrl+b");
        assert_eq!(state.terminal.mode, super::modes::TerminalMode::Normal);
        assert!(effects.contains(&Effect::Terminal(Operation::Write {
            pane: first_pane,
            bytes: vec![0x02],
        })));

        // Prefix + v splits right; Prefix + c opens a new tab
        press(&mut state, "ctrl+b");
        press(&mut state, "v");
        assert_eq!(state.terminal.tabs[0].panes.len(), 2);

        press(&mut state, "ctrl+b");
        press(&mut state, "c");
        assert_eq!(state.terminal.tabs.len(), 2);
        assert_eq!(state.terminal.tab, 1);

        // Prefix + b toggles the left Agents + Machines rail
        let rail_before = state.terminal.rail_open;
        press(&mut state, "ctrl+b");
        press(&mut state, "b");
        assert_eq!(state.terminal.rail_open, !rail_before);
    }

    #[test]
    fn terminal_osc_7501_updates_agent_rail_and_rolls_up_to_tabs() {
        let mut state = booted(160, 34);
        let spawned = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane = spawned
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("shell did not spawn");

        // Emit OSC 7501 blocked status from Claude into the pane
        let seq = b"\x1b]7501;state=blocked;agent=claude;name=Claude\x07".to_vec();
        let len = seq.len();
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                bytes: seq.into(),
                len,
            }),
        );

        let pane_ref = state.terminal.tabs[0]
            .panes
            .iter()
            .find(|p| p.id == pane)
            .expect("pane missing");
        let agent = pane_ref.agent.as_ref().expect("agent not detected");
        assert_eq!(agent.state, super::agent::AgentState::Blocked);
        assert_eq!(agent.display_name, "Claude Code");

        // Hide main chat so the full-width terminal renders the 26-col Agents + Machines rail
        press(&mut state, "ctrl+shift+b");
        let screen = render(&state);
        assert!(screen.contains("AGENTS"), "{screen}");
        assert!(screen.contains("Claude"), "{screen}");
        assert!(screen.contains("MACHINES"), "{screen}");

        // Verify mux ProgramState -> AgentState mapping
        assert_eq!(
            super::agent::AgentState::from_mux_program_state(hl_mux::model::ProgramState::Blocked),
            super::agent::AgentState::Blocked
        );
        assert_eq!(
            super::agent::AgentState::from_mux_program_state(hl_mux::model::ProgramState::Error),
            super::agent::AgentState::Blocked
        );
        assert_eq!(
            super::agent::AgentState::from_mux_program_state(hl_mux::model::ProgramState::Working),
            super::agent::AgentState::Working
        );
        assert_eq!(
            super::agent::AgentState::from_mux_program_state(hl_mux::model::ProgramState::Done),
            super::agent::AgentState::Done
        );
        assert_eq!(
            super::agent::AgentState::from_mux_program_state(hl_mux::model::ProgramState::Idle),
            super::agent::AgentState::Idle
        );
    }

    #[test]
    fn terminal_goto_machines_and_popup_overlays_open_render_and_dismiss() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );

        // 1. Go To overlay
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.goto")),
        );
        assert!(state.terminal.goto.is_some());
        assert!(super::captures_input(&state.terminal));
        let screen = render(&state);
        assert!(screen.contains("Go To Agent / Terminal"), "{screen}");
        press(&mut state, "esc");
        assert!(state.terminal.goto.is_none());

        // 2. Machines overlay with remote hosts
        update(
            &mut state,
            Action::Terminal(Msg::RemoteMachines(vec![
                super::overlays::RemoteMachineInfo {
                    name: "prod-box".into(),
                    endpoint: "ssh://dev@prod-box".into(),
                    status: super::overlays::MachineStatus::Online,
                    latency_ms: Some(14),
                    sessions: 2,
                    panes: 4,
                    tags: vec!["gpu".into()],
                    tailscale: true,
                    last_error: None,
                },
                super::overlays::RemoteMachineInfo {
                    name: "staging".into(),
                    endpoint: "ssh://dev@staging".into(),
                    status: super::overlays::MachineStatus::AuthError,
                    latency_ms: None,
                    sessions: 0,
                    panes: 0,
                    tags: Vec::new(),
                    tailscale: false,
                    last_error: Some("permission denied".into()),
                },
            ])),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.machines")),
        );
        let screen = render(&state);
        assert!(screen.contains("Machines & Remote Connections"), "{screen}");
        assert!(screen.contains("prod-box"), "{screen}");
        assert!(screen.contains("staging"), "{screen}");
        press(&mut state, "esc");
        assert!(state.terminal.machines_modal.is_none());

        // 3. Popup scratch terminal
        let effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.popup")),
        );
        let popup_id = effects
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("popup terminal did not spawn");
        assert!(render(&state).contains("Popup Terminal"));
        let close_effects = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.popup")),
        );
        assert!(close_effects.contains(&Effect::Terminal(Operation::Close(popup_id))));
        assert!(state.terminal.popup.is_none());
    }

    #[test]
    fn terminal_tab_bar_bottom_distinct_symbols_and_rail_prefs_round_trip() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );

        let before = state.prefs();
        assert!(before.terminal_rail_open);
        assert!(!before.terminal_tab_bar_bottom);
        assert!(!before.terminal_distinct_symbols);

        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggleRail")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggleTabBar")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.toggleSymbols")),
        );

        let after = state.prefs();
        assert!(!after.terminal_rail_open);
        assert!(after.terminal_tab_bar_bottom);
        assert!(after.terminal_distinct_symbols);
    }

    #[test]
    fn terminal_copy_mode_yanks_visible_text_to_clipboard() {
        let mut state = booted(160, 34);
        let spawned = update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane = spawned
            .iter()
            .find_map(|effect| match effect {
                Effect::Terminal(Operation::Spawn { pane, .. }) => Some(*pane),
                _ => None,
            })
            .expect("shell did not spawn");
        let bytes = b"hello world\r\n".to_vec();
        let len = bytes.len();
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane,
                bytes: bytes.into(),
                len,
            }),
        );

        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.copyMode")),
        );
        assert!(matches!(
            state.terminal.mode,
            super::modes::TerminalMode::Copy(_)
        ));
        // Move to row 0, start visual selection, move 4 cols right, yank
        press(&mut state, "k");
        press(&mut state, "0");
        press(&mut state, "v");
        for _ in 0..4 {
            press(&mut state, "l");
        }
        let effects = press(&mut state, "y");
        assert_eq!(state.terminal.mode, super::modes::TerminalMode::Normal);
        assert!(
            effects.contains(&Effect::CopyText("hello".into())),
            "{effects:?}"
        );
    }

    #[test]
    fn terminal_triple_click_selects_and_copies_full_line() {
        let mut state = booted(140, 30);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane_id = state.terminal.tabs[0].panes[0].id;
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane_id,
                bytes: b"alpha beta gamma\r\n".to_vec().into(),
                len: 18,
            }),
        );
        let _ = render(&state);
        let surface = super::surface_layout(
            &state.terminal,
            state.layout.terminal.unwrap(),
            state.layout.terminal_dock,
            state.layout.chat_shown,
        );
        let regions = super::terminal_regions_in_content(
            surface.content,
            &state.terminal.tabs[0].splits,
            pane_id,
            false,
        );
        let pane_rect = regions.panes[0].1;
        let content = super::pane_content(PaneKind::Shell, 1, false, pane_rect);
        let col = content.x + 2;
        let row = content.y;

        let click = |kind| crossterm::event::MouseEvent {
            kind,
            column: col,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        for _ in 0..3 {
            let _ = update(
                &mut state,
                Action::Terminal(Msg::Mouse(click(MouseEventKind::Down(MouseButton::Left)))),
            );
        }
        assert_eq!(
            state.terminal.mouse_selection.map(|s| s.mode),
            Some(super::selection::SelectionMode::Line)
        );
        let effects = update(
            &mut state,
            Action::Terminal(Msg::Mouse(click(MouseEventKind::Up(MouseButton::Left)))),
        );
        assert!(
            effects.contains(&Effect::CopyText("alpha beta gamma".into())),
            "{effects:?}"
        );
    }

    #[test]
    fn terminal_scrollback_pill_renders_and_clicks_back_to_live() {
        let mut state = booted(140, 24);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane_id = state.terminal.tabs[0].panes[0].id;
        let mut lines = String::new();
        for i in 0..50 {
            lines.push_str(&format!("line {i}\r\n"));
        }
        let len = lines.len();
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane_id,
                bytes: lines.into_bytes().into(),
                len,
            }),
        );
        let surface = super::surface_layout(
            &state.terminal,
            state.layout.terminal.unwrap(),
            state.layout.terminal_dock,
            state.layout.chat_shown,
        );
        let regions = super::terminal_regions_in_content(
            surface.content,
            &state.terminal.tabs[0].splits,
            pane_id,
            false,
        );
        let pane_rect = regions.panes[0].1;
        let content = super::pane_content(PaneKind::Shell, 1, false, pane_rect);

        // Scroll up 6 lines
        for _ in 0..2 {
            let _ = update(
                &mut state,
                Action::Terminal(Msg::Mouse(crossterm::event::MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: content.x + 1,
                    row: content.y + 1,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                })),
            );
        }
        let scrollback = state.terminal.tabs[0].panes[0]
            .parser
            .as_ref()
            .unwrap()
            .screen()
            .scrollback();
        assert!(scrollback > 0);
        let rendered = render(&state);
        assert!(rendered.contains(&format!("↑ {scrollback}")), "{rendered}");

        // Click the [↑ N] pill to jump back to live
        let pill = super::scrollback_pill_rect(content, scrollback).expect("pill rect");
        let _ = update(
            &mut state,
            Action::Terminal(Msg::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: pill.x + 1,
                row: pill.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })),
        );
        assert_eq!(
            state.terminal.tabs[0].panes[0]
                .parser
                .as_ref()
                .unwrap()
                .screen()
                .scrollback(),
            0
        );
    }

    #[test]
    fn terminal_fast_path_render_matches_overlay_path() {
        let mut parser = vt100::Parser::new(4, 20, 0);
        parser.process(b"\x1b[1;32mhello\x1b[0m world\r\nsecond line");
        let area = ratatui::layout::Rect::new(0, 0, 20, 4);
        let theme = crate::theme::Theme::dark();
        let mut fast_buf = ratatui::buffer::Buffer::empty(area);
        let mut overlay_buf = ratatui::buffer::Buffer::empty(area);
        super::render_screen(
            parser.screen(),
            area,
            &mut fast_buf,
            false,
            ratatui::style::Style::default(),
            None,
        );
        super::render_screen(
            parser.screen(),
            area,
            &mut overlay_buf,
            false,
            ratatui::style::Style::default(),
            Some(super::ScreenOverlay {
                pane: PaneId(99),
                selection: Some(&super::selection::MouseSelection {
                    pane: PaneId(1),
                    anchor: (0, 0),
                    head: (0, 0),
                    mode: super::selection::SelectionMode::Char,
                    active: false,
                }),
                copy: None,
                link: None,
                theme: &theme,
            }),
        );
        assert_eq!(fast_buf, overlay_buf);
    }

    #[test]
    fn qa_tab_bar_mouse_interactions_all_controls() {
        let mut state = booted(160, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.zoom")),
        );
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.broadcast")),
        );
        let _ = render(&state);

        let hit_for = |terminal: &super::State, target: super::TabBarHit| {
            terminal
                .last_tab_hits
                .borrow()
                .iter()
                .find(|(_, h)| *h == target)
                .map(|(r, _)| *r)
                .expect("expected tab bar hit")
        };
        let mouse_at = |kind, rect: ratatui::layout::Rect| crossterm::event::MouseEvent {
            kind,
            column: rect.x,
            row: rect.y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };

        // 1. Click "+" to add a 2nd tab
        let new_tab = hit_for(&state.terminal, super::TabBarHit::NewTab);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                new_tab,
            ))),
        );
        assert_eq!(state.terminal.tabs.len(), 2);
        assert_eq!(state.terminal.tab, 1);

        // 2. Scroll wheel up/down over tab bar cycles tabs
        let _ = render(&state);
        let tab0 = hit_for(&state.terminal, super::TabBarHit::SelectTab(0));
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(MouseEventKind::ScrollUp, tab0))),
        );
        assert_eq!(state.terminal.tab, 0);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(MouseEventKind::ScrollDown, tab0))),
        );
        assert_eq!(state.terminal.tab, 1);

        // 3. Middle-click tab 1 closes it
        let _ = render(&state);
        let tab1 = hit_for(&state.terminal, super::TabBarHit::SelectTab(1));
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Middle),
                tab1,
            ))),
        );
        assert_eq!(state.terminal.tabs.len(), 1);
        assert_eq!(state.terminal.tab, 0);

        // 4. Click Zoomed pill unzooms, click SYNC pill disables broadcast
        let _ = render(&state);
        assert!(state.terminal.tabs[0].zoomed);
        let zoom_rect = hit_for(&state.terminal, super::TabBarHit::ToggleZoom);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                zoom_rect,
            ))),
        );
        assert!(!state.terminal.tabs[0].zoomed);

        let _ = render(&state);
        assert!(state.terminal.broadcast);
        let sync_rect = hit_for(&state.terminal, super::TabBarHit::ToggleSync);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                sync_rect,
            ))),
        );
        assert!(!state.terminal.broadcast);

        // 5. Click rail toggle pill toggles rail
        let _ = render(&state);
        let rail_rect = hit_for(&state.terminal, super::TabBarHit::ToggleRail);
        assert!(state.terminal.rail_open);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                rail_rect,
            ))),
        );
        assert!(!state.terminal.rail_open);

        // 6. Click Machines pill opens Machines modal
        let _ = render(&state);
        let machines_rect = hit_for(&state.terminal, super::TabBarHit::OpenMachines);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                machines_rect,
            ))),
        );
        assert!(state.terminal.machines_modal.is_some());
        press(&mut state, "esc");
        assert!(state.terminal.machines_modal.is_none());

        // 7. Double-click active tab triggers rename picker
        let _ = render(&state);
        let active_tab = hit_for(&state.terminal, super::TabBarHit::SelectTab(0));
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                active_tab,
            ))),
        );
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                active_tab,
            ))),
        );
        assert!(render(&state).contains("Rename active terminal tab"));
        press(&mut state, "esc");

        // 8. Click close panel "×" closes terminal panel
        let _ = render(&state);
        let close_rect = hit_for(&state.terminal, super::TabBarHit::ClosePanel);
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(mouse_at(
                MouseEventKind::Down(MouseButton::Left),
                close_rect,
            ))),
        );
        assert!(!state.terminal.open);
    }

    #[test]
    fn qa_rail_local_tree_agent_jump_and_navigate_mode() {
        let mut state = booted(210, 34);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane0 = state.terminal.tabs[0].panes[0].id;
        // Put pane0 into Done state via OSC 7501 while unfocused (on tab 1)
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.newShell")),
        );
        assert_eq!(state.terminal.tab, 1);
        let osc = b"\x1b]7501;state=done;agent=claude\x07";
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane0,
                bytes: osc.to_vec().into(),
                len: osc.len(),
            }),
        );
        let rendered = render(&state);
        assert!(rendered.contains("AGENTS"), "{rendered}");
        assert!(rendered.contains("Local (2)"), "{rendered}");

        // Click the agent row in the rail to jump back to tab 0 / pane 0 and mark seen
        let agent_hit = state
            .terminal
            .last_rail_hits
            .borrow()
            .iter()
            .find(|h| matches!(h.action, super::rail::RailHit::Agent { pane, .. } if pane == pane0))
            .map(|h| h.rect)
            .expect("agent rail row");
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: agent_hit.x + 1,
                row: agent_hit.y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })),
        );
        assert_eq!(state.terminal.tab, 0);
        assert_eq!(
            state.terminal.tabs[0].panes[0]
                .agent
                .as_ref()
                .map(|a| a.state),
            Some(super::agent::AgentState::Idle)
        );

        // Navigate mode: Ctrl+B w -> j -> Esc
        press(&mut state, "ctrl+b");
        press(&mut state, "w");
        assert!(matches!(
            state.terminal.mode,
            super::modes::TerminalMode::Navigate(_)
        ));
        press(&mut state, "j");
        press(&mut state, "esc");
        assert_eq!(state.terminal.mode, super::modes::TerminalMode::Normal);
    }

    #[test]
    fn qa_selection_escape_clear_and_ctrl_click_hyperlink() {
        let mut state = booted(140, 28);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane_id = state.terminal.tabs[0].panes[0].id;
        let line = b"visit https://example.com/docs now\r\n";
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane_id,
                bytes: line.to_vec().into(),
                len: line.len(),
            }),
        );
        let _ = render(&state);
        let surface = super::surface_layout(
            &state.terminal,
            state.layout.terminal.unwrap(),
            state.layout.terminal_dock,
            state.layout.chat_shown,
        );
        let regions = super::terminal_regions_in_content(
            surface.content,
            &state.terminal.tabs[0].splits,
            pane_id,
            false,
        );
        let content = super::pane_content(PaneKind::Shell, 1, false, regions.panes[0].1);

        // Ctrl+Click on the URL opens it via Effect::OpenUrl
        let effects = update(
            &mut state,
            Action::Terminal(Msg::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: content.x + 10,
                row: content.y,
                modifiers: crossterm::event::KeyModifiers::CONTROL,
            })),
        );
        assert!(
            effects.contains(&Effect::OpenUrl("https://example.com/docs".into())),
            "{effects:?}"
        );

        // Start a selection, then press Esc in Normal mode -> clears selection cleanly without PTY write
        state.terminal.mouse_selection = Some(super::selection::MouseSelection {
            pane: pane_id,
            anchor: (0, 0),
            head: (4, 0),
            mode: super::selection::SelectionMode::Char,
            active: false,
        });
        let esc_effects = press(&mut state, "esc");
        assert!(state.terminal.mouse_selection.is_none());
        assert!(
            !esc_effects
                .iter()
                .any(|e| matches!(e, Effect::Terminal(Operation::Write { .. }))),
            "{esc_effects:?}"
        );
    }

    #[test]
    fn qa_resize_mode_and_context_menu_lifecycle() {
        let mut state = booted(150, 30);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        press(&mut state, "ctrl+b");
        press(&mut state, "v");
        assert_eq!(state.terminal.tabs[0].panes.len(), 2);

        // Enter Resize mode, nudge split, exit with Esc
        press(&mut state, "ctrl+b");
        press(&mut state, "r");
        assert_eq!(state.terminal.mode, super::modes::TerminalMode::Resize);
        press(&mut state, "h");
        press(&mut state, "l");
        press(&mut state, "esc");
        assert_eq!(state.terminal.mode, super::modes::TerminalMode::Normal);

        // Right-click inside pane opens context menu; clicking outside dismisses it
        let _ = render(&state);
        let surface = super::surface_layout(
            &state.terminal,
            state.layout.terminal.unwrap(),
            state.layout.terminal_dock,
            state.layout.chat_shown,
        );
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Right),
                column: surface.content.x + 2,
                row: surface.content.y + 2,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })),
        );
        assert!(state.terminal.context_menu.is_some());
        update(
            &mut state,
            Action::Terminal(Msg::Mouse(crossterm::event::MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 0,
                row: 0,
                modifiers: crossterm::event::KeyModifiers::NONE,
            })),
        );
        assert!(state.terminal.context_menu.is_none());
    }

    #[test]
    fn qa_agent_scan_throttles_heuristic_and_bypasses_for_osc() {
        let mut state = booted(140, 28);
        update(
            &mut state,
            Action::Command(crate::commands::Command::new("terminal.splitShell")),
        );
        let pane_id = state.terminal.tabs[0].panes[0].id;

        // First output triggers initial scan and records timestamp
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane_id,
                bytes: b"hello\r\n".to_vec().into(),
                len: 7,
            }),
        );
        let first_scan = state.terminal.tabs[0].panes[0].last_agent_scan;
        assert!(first_scan.is_some());

        // Immediate second output within 120ms does NOT rescan
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane_id,
                bytes: b"world\r\n".to_vec().into(),
                len: 7,
            }),
        );
        assert_eq!(state.terminal.tabs[0].panes[0].last_agent_scan, first_scan);

        // Once OSC 7501 sets from_osc=true, heuristic scan is bypassed completely
        let osc = b"\x1b]7501;state=working;agent=claude\x07";
        update(
            &mut state,
            Action::Terminal(Msg::Output {
                pane: pane_id,
                bytes: osc.to_vec().into(),
                len: osc.len(),
            }),
        );
        assert!(
            state.terminal.tabs[0].panes[0]
                .agent
                .as_ref()
                .is_some_and(|a| a.from_osc)
        );
    }

    #[test]
    fn scrollback_search_decodes_archived_blocks_once_and_respects_clipped_wraps() {
        let mut parser = vt100::Parser::new_with_callbacks(6, 20, 400, Replies::default());
        // Write a wrapped 20-col row pair whose first row will be clipped when resized to 10 cols:
        // "0123456789EXTRA12345" wraps into "AFTER_CLIP".
        parser.process(b"0123456789EXTRA12345AFTER_CLIP\r\n");
        for i in 0..320usize {
            let line = format!("hist-row-{i:04}\r\n");
            parser.process(line.as_bytes());
        }
        // Narrow width so the earlier 20-col wrapped row exceeds 10 cols.
        parser.screen_mut().set_size(6, 10);
        // Also write a fresh wrapped pair at 10 cols that does NOT exceed 10 cols.
        parser.process(b"WRAP_LEFT_WRAP_RIGHT\r\n");
        for i in 0..20usize {
            let line = format!("tail-{i:02}\r\n");
            parser.process(line.as_bytes());
        }

        let archived_blocks = parser.screen().scrollback_archived_blocks();
        assert!(
            archived_blocks >= 4,
            "expected multiple archived blocks, got {archived_blocks}"
        );

        // Non-matching search at offset 0 must decode each archived block exactly once.
        let before = vt100::scrollback_block_decode_count();
        assert_eq!(
            super::search_scrollback_before(&mut parser, "no-such-needle-xyz", None),
            None
        );
        let decodes = vt100::scrollback_block_decode_count() - before;
        assert_eq!(
            decodes, archived_blocks as u64,
            "scrollback search should decode each archived block once"
        );

        // Soft-wrapped row that fits within `cols` matches across the wrap boundary.
        assert!(super::search_scrollback_before(&mut parser, "left_wrap_right", None).is_some());
        parser.screen_mut().set_scrollback(0);

        // Soft-wrapped row that exceeds `cols` (clipped) must NOT join across the clipped tail.
        assert_eq!(
            super::search_scrollback_before(&mut parser, "0123456789after_clip", None),
            None
        );
    }
}

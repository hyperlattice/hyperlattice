use super::PaneId;
use super::agent::AgentState;
use crate::theme::{Role, Theme};
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::widgets::{Block, BorderType, Clear, Widget};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineStatus {
    Online,
    Connecting,
    Reconnecting,
    AuthError,
    Error(String),
    Offline,
}

impl MachineStatus {
    pub fn badge(&self) -> &'static str {
        match self {
            Self::Online => "live",
            Self::Connecting => "connecting",
            Self::Reconnecting => "reconnecting",
            Self::AuthError => "! auth",
            Self::Error(_) => "! error",
            Self::Offline => "offline",
        }
    }

    pub fn role(&self) -> Role {
        match self {
            Self::Online => Role::Success,
            Self::Connecting | Self::Reconnecting => Role::Warning,
            Self::AuthError | Self::Error(_) => Role::Error,
            Self::Offline => Role::TextFaint,
        }
    }

    pub fn is_online(&self) -> bool {
        matches!(self, Self::Online)
    }

    pub fn is_problem(&self) -> bool {
        matches!(self, Self::AuthError | Self::Error(_) | Self::Offline)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteMachineInfo {
    pub name: String,
    pub endpoint: String,
    pub status: MachineStatus,
    pub latency_ms: Option<u32>,
    pub sessions: usize,
    pub panes: usize,
    pub tags: Vec<String>,
    pub tailscale: bool,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextAction {
    SplitRight,
    SplitDown,
    ZoomPane,
    CopyMode,
    CopyVisible,
    RenamePane,
    ToggleBroadcast,
    ClosePane(PaneId),
    NewTab,
    RenameTab,
    CloseTab,
    OpenGoto,
    OpenMachines,
    TogglePopup,
    ToggleTabBarPosition,
    SpawnOnHost(String),
    AttachSession { host: String, session: String },
    RefreshHosts,
    RemoveHost(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenuItem {
    pub label: String,
    pub shortcut: &'static str,
    pub action: ContextAction,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextMenu {
    pub title: String,
    pub anchor_x: u16,
    pub anchor_y: u16,
    pub items: Vec<ContextMenuItem>,
    pub selected: usize,
}

impl ContextMenu {
    pub fn for_pane(x: u16, y: u16, pane: PaneId, zoomed: bool, broadcast: bool) -> Self {
        Self {
            title: "Pane".into(),
            anchor_x: x,
            anchor_y: y,
            selected: 0,
            items: vec![
                ContextMenuItem {
                    label: "Split right".into(),
                    shortcut: "v",
                    action: ContextAction::SplitRight,
                },
                ContextMenuItem {
                    label: "Split down".into(),
                    shortcut: "-",
                    action: ContextAction::SplitDown,
                },
                ContextMenuItem {
                    label: if zoomed { "Unzoom pane" } else { "Zoom pane" }.into(),
                    shortcut: "z",
                    action: ContextAction::ZoomPane,
                },
                ContextMenuItem {
                    label: "Copy mode".into(),
                    shortcut: "[",
                    action: ContextAction::CopyMode,
                },
                ContextMenuItem {
                    label: "Copy visible".into(),
                    shortcut: "",
                    action: ContextAction::CopyVisible,
                },
                ContextMenuItem {
                    label: "Rename pane".into(),
                    shortcut: "R",
                    action: ContextAction::RenamePane,
                },
                ContextMenuItem {
                    label: if broadcast {
                        "Stop sync broadcast"
                    } else {
                        "Sync input to all panes"
                    }
                    .into(),
                    shortcut: "s",
                    action: ContextAction::ToggleBroadcast,
                },
                ContextMenuItem {
                    label: "Popup scratch terminal".into(),
                    shortcut: "t",
                    action: ContextAction::TogglePopup,
                },
                ContextMenuItem {
                    label: "Remote machines...".into(),
                    shortcut: "m",
                    action: ContextAction::OpenMachines,
                },
                ContextMenuItem {
                    label: "Close pane".into(),
                    shortcut: "x",
                    action: ContextAction::ClosePane(pane),
                },
            ],
        }
    }

    pub fn for_tab(x: u16, y: u16, bottom_bar: bool) -> Self {
        Self {
            title: "Tab".into(),
            anchor_x: x,
            anchor_y: y,
            selected: 0,
            items: vec![
                ContextMenuItem {
                    label: "New tab".into(),
                    shortcut: "c",
                    action: ContextAction::NewTab,
                },
                ContextMenuItem {
                    label: "Rename tab".into(),
                    shortcut: "T",
                    action: ContextAction::RenameTab,
                },
                ContextMenuItem {
                    label: "Go To agent / pane".into(),
                    shortcut: "g",
                    action: ContextAction::OpenGoto,
                },
                ContextMenuItem {
                    label: if bottom_bar {
                        "Move tab bar to top"
                    } else {
                        "Move tab bar to bottom"
                    }
                    .into(),
                    shortcut: "B",
                    action: ContextAction::ToggleTabBarPosition,
                },
                ContextMenuItem {
                    label: "Close tab".into(),
                    shortcut: "X",
                    action: ContextAction::CloseTab,
                },
            ],
        }
    }

    pub fn for_host(x: u16, y: u16, host: &str) -> Self {
        Self {
            title: host.to_owned(),
            anchor_x: x,
            anchor_y: y,
            selected: 0,
            items: vec![
                ContextMenuItem {
                    label: format!("Spawn shell on {host}"),
                    shortcut: "",
                    action: ContextAction::SpawnOnHost(host.to_owned()),
                },
                ContextMenuItem {
                    label: "Refresh / reconnect".into(),
                    shortcut: "r",
                    action: ContextAction::RefreshHosts,
                },
                ContextMenuItem {
                    label: "Manage all machines...".into(),
                    shortcut: "m",
                    action: ContextAction::OpenMachines,
                },
                ContextMenuItem {
                    label: format!("Remove {host}"),
                    shortcut: "",
                    action: ContextAction::RemoveHost(host.to_owned()),
                },
            ],
        }
    }

    pub fn rect(&self, bounds: Rect) -> Rect {
        let width = self
            .items
            .iter()
            .map(|item| item.label.width() + item.shortcut.width() + 6)
            .max()
            .unwrap_or(20)
            .clamp(22, 36) as u16;
        let width = width.min(bounds.width);
        let height = ((self.items.len() as u16) + 2).min(bounds.height);
        let x = self
            .anchor_x
            .min(bounds.right().saturating_sub(width))
            .max(bounds.x);
        let y = self
            .anchor_y
            .min(bounds.bottom().saturating_sub(height))
            .max(bounds.y);
        Rect::new(x, y, width, height)
    }

    pub fn render(&self, bounds: Rect, theme: &Theme, buf: &mut Buffer) {
        let rect = self.rect(bounds);
        let Some(inner) = ui::panel(rect, buf, &self.title, theme) else {
            return;
        };
        for (index, item) in self.items.iter().enumerate() {
            let row = inner.y + index as u16;
            if row >= inner.bottom() {
                break;
            }
            let row_rect = Rect::new(inner.x, row, inner.width, 1);
            let is_sel = index == self.selected;
            let style = if is_sel {
                theme.pair(Role::SelectionFg, Role::SelectionBg)
            } else {
                theme.pair(Role::Text, Role::OverlayBg)
            };
            buf.set_style(row_rect, style);
            buf.set_stringn(
                inner.x + 1,
                row,
                &item.label,
                usize::from(inner.width.saturating_sub(5)),
                style,
            );
            if !item.shortcut.is_empty() && inner.width > 4 {
                let sx = inner.right().saturating_sub(item.shortcut.len() as u16 + 1);
                let hint_style = if is_sel {
                    style
                } else {
                    theme.pair(Role::TextFaint, Role::OverlayBg)
                };
                buf.set_stringn(sx, row, item.shortcut, item.shortcut.len(), hint_style);
            }
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Option<ContextAction>> {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(None),
            KeyCode::Up | KeyCode::Char('k') => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + self.items.len() - 1) % self.items.len();
                }
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + 1) % self.items.len();
                }
                None
            }
            KeyCode::Enter => Some(self.items.get(self.selected).map(|i| i.action.clone())),
            _ => None,
        }
    }

    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        bounds: Rect,
    ) -> Option<Option<ContextAction>> {
        let rect = self.rect(bounds);
        let inside = ui::contains(rect, mouse.column, mouse.row);
        if !inside {
            if matches!(mouse.kind, MouseEventKind::Down(_)) {
                return Some(None);
            }
            return None;
        }
        let inner_y = rect.y + 1;
        let inner_bottom = rect.bottom().saturating_sub(1);
        if mouse.row >= inner_y && mouse.row < inner_bottom {
            let idx = usize::from(mouse.row - inner_y);
            if idx < self.items.len() {
                self.selected = idx;
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    return Some(Some(self.items[idx].action.clone()));
                }
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GotoFilter {
    #[default]
    All,
    Blocked,
    Working,
    Done,
    Idle,
}

impl GotoFilter {
    pub fn matches(self, state: Option<AgentState>) -> bool {
        match self {
            Self::All => true,
            Self::Blocked => state == Some(AgentState::Blocked),
            Self::Working => state == Some(AgentState::Working),
            Self::Done => state == Some(AgentState::Done),
            Self::Idle => state == Some(AgentState::Idle),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Blocked => "Blocked",
            Self::Working => "Working",
            Self::Done => "Done",
            Self::Idle => "Idle",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GotoTarget {
    LocalPane { tab: usize, pane: PaneId },
    RemoteSession { host: String, session: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GotoEntry {
    pub machine: String,
    pub tab_label: String,
    pub pane_label: String,
    pub agent_name: Option<String>,
    pub state: Option<AgentState>,
    pub cwd: Option<String>,
    pub target: GotoTarget,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GotoPicker {
    pub filter: GotoFilter,
    pub searching: bool,
    pub query: String,
    pub selected: usize,
    pub scroll: usize,
}

impl GotoPicker {
    pub fn filtered_indices(&self, entries: &[GotoEntry]) -> Vec<usize> {
        let needle = self.query.trim().to_ascii_lowercase();
        entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                self.filter.matches(entry.state)
                    && (needle.is_empty()
                        || entry.machine.to_ascii_lowercase().contains(&needle)
                        || entry.tab_label.to_ascii_lowercase().contains(&needle)
                        || entry.pane_label.to_ascii_lowercase().contains(&needle)
                        || entry
                            .agent_name
                            .as_deref()
                            .is_some_and(|a| a.to_ascii_lowercase().contains(&needle))
                        || entry
                            .cwd
                            .as_deref()
                            .is_some_and(|c| c.to_ascii_lowercase().contains(&needle)))
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        entries: &[GotoEntry],
    ) -> Option<Option<GotoTarget>> {
        let indices = self.filtered_indices(entries);
        if self.searching {
            match key.code {
                KeyCode::Esc => {
                    self.searching = false;
                }
                KeyCode::Enter => {
                    self.searching = false;
                    if let Some(&idx) = indices.get(self.selected) {
                        return Some(Some(entries[idx].target.clone()));
                    }
                }
                KeyCode::Backspace => {
                    self.query.pop();
                    self.selected = 0;
                    self.scroll = 0;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.clear();
                    self.selected = 0;
                    self.scroll = 0;
                }
                KeyCode::Up => {
                    self.selected = self.selected.saturating_sub(1);
                }
                KeyCode::Down if !indices.is_empty() => {
                    self.selected = (self.selected + 1).min(indices.len() - 1);
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.query.push(ch);
                    self.selected = 0;
                    self.scroll = 0;
                }
                _ => {}
            }
            return None;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return Some(None),
            KeyCode::Char('/') => {
                self.searching = true;
            }
            KeyCode::Char('a') => {
                self.filter = GotoFilter::All;
                self.selected = 0;
                self.scroll = 0;
            }
            KeyCode::Char('b') => {
                self.filter = GotoFilter::Blocked;
                self.selected = 0;
                self.scroll = 0;
            }
            KeyCode::Char('w') => {
                self.filter = GotoFilter::Working;
                self.selected = 0;
                self.scroll = 0;
            }
            KeyCode::Char('d') => {
                self.filter = GotoFilter::Done;
                self.selected = 0;
                self.scroll = 0;
            }
            KeyCode::Char('i') => {
                self.filter = GotoFilter::Idle;
                self.selected = 0;
                self.scroll = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') if !indices.is_empty() => {
                self.selected = (self.selected + 1).min(indices.len() - 1);
            }
            KeyCode::Enter => {
                if let Some(&idx) = indices.get(self.selected) {
                    return Some(Some(entries[idx].target.clone()));
                }
                return Some(None);
            }
            _ => {}
        }
        None
    }

    pub fn panel_area(bounds: Rect) -> Rect {
        let width = bounds.width.saturating_sub(6).clamp(42, 78);
        let height = bounds.height.saturating_sub(4).clamp(12, 24);
        ui::centered(bounds, width, height)
    }

    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        bounds: Rect,
        entries: &[GotoEntry],
    ) -> Option<Option<GotoTarget>> {
        let area = Self::panel_area(bounds);
        let indices = self.filtered_indices(entries);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !ui::contains(area, mouse.column, mouse.row) {
                    return Some(None);
                }
                let inner = Rect::new(
                    area.x + 1,
                    area.y + 1,
                    area.width.saturating_sub(2),
                    area.height.saturating_sub(2),
                );
                // Row 0: filter chips
                if mouse.row == inner.y {
                    let mut x = inner.x + 1;
                    for (filter, key) in [
                        (GotoFilter::All, "a"),
                        (GotoFilter::Blocked, "b"),
                        (GotoFilter::Working, "w"),
                        (GotoFilter::Done, "d"),
                        (GotoFilter::Idle, "i"),
                    ] {
                        let chip = format!(" {key}:{} ", filter.label());
                        let w = chip.width() as u16;
                        if mouse.column >= x && mouse.column < x + w {
                            self.filter = filter;
                            self.selected = 0;
                            self.scroll = 0;
                            return None;
                        }
                        x += w + 1;
                    }
                    return None;
                }
                // Row 1: search bar
                if mouse.row == inner.y + 1 {
                    self.searching = true;
                    return None;
                }
                // Rows 3..: entries list
                let list_top = inner.y + 3;
                let list_bottom = inner.bottom().saturating_sub(1);
                if mouse.row >= list_top && mouse.row < list_bottom {
                    let row_idx = self.scroll + usize::from(mouse.row - list_top);
                    if let Some(&entry_idx) = indices.get(row_idx) {
                        return Some(Some(entries[entry_idx].target.clone()));
                    }
                }
                None
            }
            MouseEventKind::Moved => {
                if ui::contains(area, mouse.column, mouse.row) {
                    let list_top = area.y + 4;
                    let list_bottom = area.bottom().saturating_sub(2);
                    if mouse.row >= list_top && mouse.row < list_bottom {
                        let row_idx = self.scroll + usize::from(mouse.row - list_top);
                        if row_idx < indices.len() {
                            self.selected = row_idx;
                        }
                    }
                }
                None
            }
            MouseEventKind::ScrollUp => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            MouseEventKind::ScrollDown if !indices.is_empty() => {
                self.selected = (self.selected + 1).min(indices.len() - 1);
                None
            }
            _ => None,
        }
    }

    pub fn render(
        &self,
        entries: &[GotoEntry],
        distinct_symbols: bool,
        bounds: Rect,
        theme: &Theme,
        buf: &mut Buffer,
    ) {
        let area = Self::panel_area(bounds);
        let Some(inner) = ui::panel(area, buf, "Go To Agent / Terminal", theme) else {
            return;
        };
        if inner.height < 4 {
            return;
        }

        // Row 0: Filter chips + search indicator
        let mut x = inner.x + 1;
        for (filter, key) in [
            (GotoFilter::All, "a"),
            (GotoFilter::Blocked, "b"),
            (GotoFilter::Working, "w"),
            (GotoFilter::Done, "d"),
            (GotoFilter::Idle, "i"),
        ] {
            let chip = format!(" {key}:{} ", filter.label());
            let w = chip.width() as u16;
            if x + w >= inner.right() {
                break;
            }
            let style = if self.filter == filter {
                theme
                    .pair(Role::TextInverse, Role::Accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.pair(Role::TextMuted, Role::OverlayBg)
            };
            buf.set_stringn(x, inner.y, &chip, usize::from(w), style);
            x += w + 1;
        }

        // Row 1: Search bar
        let search_y = inner.y + 1;
        let search_text = if self.searching {
            format!(" /{}█", self.query)
        } else if !self.query.is_empty() {
            format!(" /{}", self.query)
        } else {
            " Press / to search agents, panes, tabs, machines, paths...".to_owned()
        };
        let search_style = if self.searching || !self.query.is_empty() {
            theme.pair(Role::Accent, Role::OverlayBg)
        } else {
            theme.pair(Role::TextFaint, Role::OverlayBg)
        };
        buf.set_stringn(
            inner.x,
            search_y,
            search_text,
            usize::from(inner.width),
            search_style,
        );

        let list_y = inner.y + 2;
        let footer_y = inner.bottom() - 1;
        let list_h = usize::from(footer_y.saturating_sub(list_y));
        let indices = self.filtered_indices(entries);
        let selected = self.selected.min(indices.len().saturating_sub(1));
        let scroll = if selected >= self.scroll + list_h {
            selected + 1 - list_h
        } else if selected < self.scroll {
            selected
        } else {
            self.scroll
        };

        if indices.is_empty() {
            buf.set_stringn(
                inner.x + 1,
                list_y,
                "No matching agents or terminals.",
                usize::from(inner.width.saturating_sub(2)),
                theme.pair(Role::TextMuted, Role::OverlayBg),
            );
        } else {
            for (row_offset, &entry_idx) in indices.iter().skip(scroll).take(list_h).enumerate() {
                let entry = &entries[entry_idx];
                let y = list_y + row_offset as u16;
                let row_rect = Rect::new(inner.x, y, inner.width, 1);
                let is_sel = scroll + row_offset == selected;
                let bg = if is_sel {
                    Role::SelectionBg
                } else {
                    Role::OverlayBg
                };
                let fg = if is_sel {
                    Role::SelectionFg
                } else {
                    Role::Text
                };
                buf.set_style(row_rect, theme.pair(fg, bg));

                let mut cx = inner.x + 1;
                if let Some(state) = entry.state {
                    let dot = state.indicator(distinct_symbols);
                    buf.set_stringn(cx, y, dot, 2, theme.pair(state.role(), bg));
                    cx += 2;
                } else {
                    buf.set_stringn(cx, y, "›", 1, theme.pair(Role::TextMuted, bg));
                    cx += 2;
                }

                let machine_tag = format!("[{}] ", entry.machine);
                let mw = (machine_tag.width() as u16).min(inner.right().saturating_sub(cx));
                buf.set_stringn(
                    cx,
                    y,
                    &machine_tag,
                    usize::from(mw),
                    theme.pair(
                        if is_sel {
                            Role::SelectionFg
                        } else {
                            Role::Accent
                        },
                        bg,
                    ),
                );
                cx += mw;

                let title = match &entry.agent_name {
                    Some(agent) => format!("{agent} · {}", entry.pane_label),
                    None => entry.pane_label.clone(),
                };
                let room = usize::from(inner.right().saturating_sub(cx + 1));
                buf.set_stringn(cx, y, title, room, theme.pair(fg, bg));
            }
        }

        // Footer: selected destination path + tab
        let footer_text = indices
            .get(selected)
            .map(|&idx| {
                let e = &entries[idx];
                let path = e.cwd.as_deref().unwrap_or("");
                if path.is_empty() {
                    format!(" {} · {} · Enter jump · Esc close", e.machine, e.tab_label)
                } else {
                    format!(" {} · {} · {}", e.machine, e.tab_label, path)
                }
            })
            .unwrap_or_else(|| " Enter jump · Esc close".to_owned());
        buf.set_stringn(
            inner.x,
            footer_y,
            footer_text,
            usize::from(inner.width),
            theme.pair(Role::TextMuted, Role::OverlayBg),
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddMachineField {
    Name,
    Endpoint,
    Tailscale,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddMachineForm {
    pub field: AddMachineField,
    pub name: String,
    pub endpoint: String,
    pub tailscale: bool,
    pub error: Option<String>,
}

impl Default for AddMachineForm {
    fn default() -> Self {
        Self {
            field: AddMachineField::Name,
            name: String::new(),
            endpoint: String::new(),
            tailscale: false,
            error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachinesOutcome {
    Close,
    SpawnLocal,
    SpawnOnHost(String),
    Refresh,
    AddHost {
        name: String,
        endpoint: String,
        tailscale: bool,
    },
    RemoveHost(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachinesModal {
    pub selected: usize,
    pub adding: Option<AddMachineForm>,
}

impl MachinesModal {
    pub fn handle_key(
        &mut self,
        key: KeyEvent,
        machines: &[RemoteMachineInfo],
    ) -> Option<MachinesOutcome> {
        if let Some(form) = self.adding.as_mut() {
            match key.code {
                KeyCode::Esc => {
                    self.adding = None;
                }
                KeyCode::Tab | KeyCode::Down => {
                    form.field = match form.field {
                        AddMachineField::Name => AddMachineField::Endpoint,
                        AddMachineField::Endpoint => AddMachineField::Tailscale,
                        AddMachineField::Tailscale => AddMachineField::Name,
                    };
                }
                KeyCode::BackTab | KeyCode::Up => {
                    form.field = match form.field {
                        AddMachineField::Name => AddMachineField::Tailscale,
                        AddMachineField::Endpoint => AddMachineField::Name,
                        AddMachineField::Tailscale => AddMachineField::Endpoint,
                    };
                }
                KeyCode::Char(' ') if form.field == AddMachineField::Tailscale => {
                    form.tailscale = !form.tailscale;
                }
                KeyCode::Backspace => match form.field {
                    AddMachineField::Name => {
                        form.name.pop();
                    }
                    AddMachineField::Endpoint => {
                        form.endpoint.pop();
                    }
                    AddMachineField::Tailscale => {}
                },
                KeyCode::Enter => {
                    let name = form.name.trim().to_owned();
                    let raw_endpoint = form.endpoint.trim().to_owned();
                    if name.is_empty() {
                        form.error = Some("Enter a machine name (e.g. workbox)".into());
                        return None;
                    }
                    let endpoint = if raw_endpoint.is_empty() {
                        format!("ssh://{name}/127.0.0.1:7411")
                    } else if raw_endpoint.starts_with("ssh://")
                        || raw_endpoint.starts_with("tcp://")
                    {
                        raw_endpoint
                    } else {
                        format!("ssh://{raw_endpoint}/127.0.0.1:7411")
                    };
                    let tailscale = form.tailscale;
                    self.adding = None;
                    return Some(MachinesOutcome::AddHost {
                        name,
                        endpoint,
                        tailscale,
                    });
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    form.error = None;
                    match form.field {
                        AddMachineField::Name => form.name.push(ch),
                        AddMachineField::Endpoint => form.endpoint.push(ch),
                        AddMachineField::Tailscale => {}
                    }
                }
                _ => {}
            }
            return None;
        }

        // Row 0 is Local, rows 1..=machines.len() are remote machines.
        let total = 1 + machines.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => Some(MachinesOutcome::Close),
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(total.saturating_sub(1));
                None
            }
            KeyCode::Char('a') | KeyCode::Char('+') => {
                self.adding = Some(AddMachineForm::default());
                None
            }
            KeyCode::Char('r') => Some(MachinesOutcome::Refresh),
            KeyCode::Char('d') | KeyCode::Delete => {
                if self.selected > 0
                    && let Some(machine) = machines.get(self.selected - 1)
                {
                    return Some(MachinesOutcome::RemoveHost(machine.name.clone()));
                }
                None
            }
            KeyCode::Enter | KeyCode::Char('s') => {
                if self.selected == 0 {
                    Some(MachinesOutcome::SpawnLocal)
                } else {
                    machines
                        .get(self.selected - 1)
                        .map(|m| MachinesOutcome::SpawnOnHost(m.name.clone()))
                }
            }
            _ => None,
        }
    }

    pub fn panel_area(bounds: Rect) -> Rect {
        let width = bounds.width.saturating_sub(6).clamp(48, 82);
        let height = bounds.height.saturating_sub(4).clamp(14, 24);
        ui::centered(bounds, width, height)
    }

    pub fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        bounds: Rect,
        machines: &[RemoteMachineInfo],
    ) -> Option<MachinesOutcome> {
        let area = Self::panel_area(bounds);
        let total = 1 + machines.len();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if !ui::contains(area, mouse.column, mouse.row) {
                    return Some(MachinesOutcome::Close);
                }
                if self.adding.is_some() {
                    return None;
                }
                let list_top = area.y + 1;
                let list_bottom = area.bottom().saturating_sub(2);
                if mouse.row >= list_top && mouse.row < list_bottom {
                    let row_idx = usize::from(mouse.row - list_top);
                    if row_idx == 0 {
                        return Some(MachinesOutcome::SpawnLocal);
                    }
                    if let Some(machine) = machines.get(row_idx - 1) {
                        return Some(MachinesOutcome::SpawnOnHost(machine.name.clone()));
                    }
                }
                None
            }
            MouseEventKind::Moved if self.adding.is_none() => {
                if ui::contains(area, mouse.column, mouse.row) {
                    let list_top = area.y + 1;
                    let list_bottom = area.bottom().saturating_sub(2);
                    if mouse.row >= list_top && mouse.row < list_bottom {
                        let row_idx = usize::from(mouse.row - list_top);
                        if row_idx < total {
                            self.selected = row_idx;
                        }
                    }
                }
                None
            }
            MouseEventKind::ScrollUp if self.adding.is_none() => {
                self.selected = self.selected.saturating_sub(1);
                None
            }
            MouseEventKind::ScrollDown if self.adding.is_none() && total > 0 => {
                self.selected = (self.selected + 1).min(total - 1);
                None
            }
            _ => None,
        }
    }

    pub fn render(
        &self,
        machines: &[RemoteMachineInfo],
        local_panes: usize,
        bounds: Rect,
        theme: &Theme,
        buf: &mut Buffer,
    ) {
        let area = Self::panel_area(bounds);
        let Some(inner) = ui::panel(area, buf, "Machines & Remote Connections", theme) else {
            return;
        };
        if inner.height < 6 {
            return;
        }

        if let Some(form) = &self.adding {
            let mut y = inner.y;
            buf.set_stringn(
                inner.x + 1,
                y,
                "Add SSH or TCP/Tailscale Machine",
                usize::from(inner.width.saturating_sub(2)),
                theme
                    .pair(Role::Accent, Role::OverlayBg)
                    .add_modifier(Modifier::BOLD),
            );
            y += 2;
            let field_style = |active: bool| {
                if active {
                    theme.pair(Role::SelectionFg, Role::SelectionBg)
                } else {
                    theme.pair(Role::Text, Role::OverlayBg)
                }
            };
            let name_line = format!(
                " Name:     {}{}",
                form.name,
                if form.field == AddMachineField::Name {
                    "█"
                } else {
                    ""
                }
            );
            buf.set_stringn(
                inner.x,
                y,
                name_line,
                usize::from(inner.width),
                field_style(form.field == AddMachineField::Name),
            );
            y += 2;
            let ep_line = format!(
                " Endpoint: {}{}",
                form.endpoint,
                if form.field == AddMachineField::Endpoint {
                    "█"
                } else {
                    ""
                }
            );
            buf.set_stringn(
                inner.x,
                y,
                ep_line,
                usize::from(inner.width),
                field_style(form.field == AddMachineField::Endpoint),
            );
            y += 1;
            buf.set_stringn(
                inner.x + 11,
                y,
                "e.g. user@workbox, ssh://user@host/127.0.0.1:7411, or tcp://100.x.y.z:7411",
                usize::from(inner.width.saturating_sub(12)),
                theme.pair(Role::TextFaint, Role::OverlayBg),
            );
            y += 2;
            let ts_line = format!(
                " [{}] Tailscale whois auth (for tokenless tcp://)",
                if form.tailscale { "x" } else { " " }
            );
            buf.set_stringn(
                inner.x,
                y,
                ts_line,
                usize::from(inner.width),
                field_style(form.field == AddMachineField::Tailscale),
            );
            if let Some(err) = &form.error
                && y + 2 < inner.bottom()
            {
                buf.set_stringn(
                    inner.x + 1,
                    y + 2,
                    err,
                    usize::from(inner.width.saturating_sub(2)),
                    theme.pair(Role::Error, Role::OverlayBg),
                );
            }
            buf.set_stringn(
                inner.x + 1,
                inner.bottom() - 1,
                "Tab next field · Space toggle · Enter save · Esc back",
                usize::from(inner.width.saturating_sub(2)),
                theme.pair(Role::TextMuted, Role::OverlayBg),
            );
            return;
        }

        let footer_y = inner.bottom() - 1;
        let mut y = inner.y;

        // Row 0: Local machine
        let local_sel = self.selected == 0;
        let local_bg = if local_sel {
            Role::SelectionBg
        } else {
            Role::OverlayBg
        };
        let local_fg = if local_sel {
            Role::SelectionFg
        } else {
            Role::Text
        };
        buf.set_style(
            Rect::new(inner.x, y, inner.width, 1),
            theme.pair(local_fg, local_bg),
        );
        buf.set_stringn(inner.x + 1, y, "●", 1, theme.pair(Role::Success, local_bg));
        buf.set_stringn(
            inner.x + 3,
            y,
            format!("Local · {local_panes} pane(s) · local mux"),
            usize::from(inner.width.saturating_sub(4)),
            theme.pair(local_fg, local_bg),
        );
        y += 1;

        for (idx, machine) in machines.iter().enumerate() {
            if y >= footer_y.saturating_sub(1) {
                break;
            }
            let is_sel = self.selected == idx + 1;
            let bg = if is_sel {
                Role::SelectionBg
            } else {
                Role::OverlayBg
            };
            let fg = if is_sel {
                Role::SelectionFg
            } else if machine.status.is_problem() {
                Role::TextMuted
            } else {
                Role::Text
            };
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), theme.pair(fg, bg));
            let dot = if machine.status.is_online() {
                "●"
            } else {
                "○"
            };
            buf.set_stringn(
                inner.x + 1,
                y,
                dot,
                1,
                theme.pair(machine.status.role(), bg),
            );
            let latency = machine
                .latency_ms
                .map(|ms| format!(" · {ms}ms"))
                .unwrap_or_default();
            let line = format!(
                "{} [{}]{latency} · {} sess · {} pane(s) · {}",
                machine.name,
                machine.status.badge(),
                machine.sessions,
                machine.panes,
                machine.endpoint
            );
            buf.set_stringn(
                inner.x + 3,
                y,
                line,
                usize::from(inner.width.saturating_sub(4)),
                theme.pair(fg, bg),
            );
            y += 1;
        }

        if machines.is_empty() && y + 1 < footer_y {
            buf.set_stringn(
                inner.x + 1,
                y + 1,
                "No remote machines saved yet. Press 'a' to add an SSH or Tailscale host.",
                usize::from(inner.width.saturating_sub(2)),
                theme.pair(Role::TextMuted, Role::OverlayBg),
            );
        }

        // Error detail line for selected remote machine if any
        if self.selected > 0
            && let Some(machine) = machines.get(self.selected - 1)
            && let Some(err) = &machine.last_error
            && footer_y > inner.y + 2
        {
            buf.set_stringn(
                inner.x + 1,
                footer_y - 1,
                format!("! {err}  (try: hyperlattice hosts status {})", machine.name),
                usize::from(inner.width.saturating_sub(2)),
                theme.pair(Role::Warning, Role::OverlayBg),
            );
        }

        buf.set_stringn(
            inner.x + 1,
            footer_y,
            "Enter/s spawn shell · a add machine · r refresh · d remove · Esc close",
            usize::from(inner.width.saturating_sub(2)),
            theme.pair(Role::TextMuted, Role::OverlayBg),
        );
    }
}

pub fn popup_area(bounds: Rect) -> Rect {
    let width = ((u32::from(bounds.width) * 80) / 100)
        .clamp(36, u32::from(bounds.width.saturating_sub(2).max(1))) as u16;
    let height = ((u32::from(bounds.height) * 80) / 100)
        .clamp(12, u32::from(bounds.height.saturating_sub(2).max(1))) as u16;
    ui::centered(bounds, width, height)
}

pub fn render_popup_frame(
    bounds: Rect,
    title: &str,
    theme: &Theme,
    buf: &mut Buffer,
) -> Option<Rect> {
    let rect = popup_area(bounds);
    Clear.render(rect, buf);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .title(format!(" {title} · Ctrl+B t to close "))
        .border_style(theme.fg(Role::Accent))
        .style(theme.pair(Role::Text, Role::TerminalBg));
    let inner = block.inner(rect);
    block.render(rect, buf);
    (!inner.is_empty()).then_some(inner)
}

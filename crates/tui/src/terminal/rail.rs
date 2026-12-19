use super::PaneId;
use super::agent::AgentState;
use super::overlays::RemoteMachineInfo;
use crate::theme::{Role, Theme};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

pub const RAIL_WIDTH: u16 = 26;
pub const RAIL_MIN_TERMINAL_WIDTH: u16 = 66;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailAgentRow {
    pub tab: usize,
    pub pane: PaneId,
    pub machine: String,
    pub agent_name: String,
    pub pane_label: String,
    pub state: AgentState,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailSessionRow {
    pub host: String,
    pub session: String,
    pub label: String,
    pub panes: usize,
    pub online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RailLocalTabRow {
    pub tab: usize,
    pub label: String,
    pub panes: usize,
    pub state: Option<AgentState>,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RailHit {
    AddMachine,
    ToggleRail,
    Agent { tab: usize, pane: PaneId },
    SelectTab(usize),
    ToggleMachineCollapse(String),
    MachineError { name: String, error: String },
    SpawnLocal,
    SpawnRemote(String),
    AttachRemote { host: String, session: String },
}

#[derive(Clone, Debug)]
pub struct RailRowHit {
    pub rect: Rect,
    pub action: RailHit,
    pub host_context: Option<String>,
}

pub struct RailRenderOut {
    pub hits: Vec<RailRowHit>,
    pub nav_actions: Vec<RailHit>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_rail(
    area: Rect,
    agents: &[RailAgentRow],
    local_tabs: &[RailLocalTabRow],
    machines: &[RemoteMachineInfo],
    remote_sessions: &[RailSessionRow],
    local_panes: usize,
    collapsed_machines: &HashSet<String>,
    distinct_symbols: bool,
    navigate_cursor: Option<usize>,
    theme: &Theme,
    buf: &mut Buffer,
) -> RailRenderOut {
    let mut out = RailRenderOut {
        hits: Vec::new(),
        nav_actions: Vec::new(),
    };
    if area.width < 10 || area.height < 4 {
        return out;
    }

    let bg = Role::SidebarBg;
    buf.set_style(area, theme.pair(Role::Text, bg));

    // Right vertical divider separating the rail from the terminal panes.
    let divider_x = area.right() - 1;
    let divider_style = theme.pair(Role::Border, bg);
    for y in area.y..area.bottom() {
        buf.set_stringn(divider_x, y, "│", 1, divider_style);
    }

    let inner_w = area.width.saturating_sub(1);
    let mut y = area.y;

    // ── AGENTS section header ──
    let blocked_count = agents
        .iter()
        .filter(|a| a.state == AgentState::Blocked)
        .count();
    let agents_heading = if blocked_count > 0 {
        format!(" AGENTS ({} · {}!)", agents.len(), blocked_count)
    } else if !agents.is_empty() {
        format!(" AGENTS ({})", agents.len())
    } else {
        " AGENTS".to_owned()
    };
    buf.set_stringn(
        area.x,
        y,
        agents_heading,
        usize::from(inner_w.saturating_sub(3)),
        theme
            .pair(Role::SidebarHeading, bg)
            .add_modifier(Modifier::BOLD),
    );
    // Collapse rail button `«`
    let collapse_rect = Rect::new(area.x + inner_w.saturating_sub(3), y, 3, 1);
    buf.set_stringn(
        collapse_rect.x,
        collapse_rect.y,
        " « ",
        3,
        theme.pair(Role::TextMuted, bg),
    );
    out.hits.push(RailRowHit {
        rect: collapse_rect,
        action: RailHit::ToggleRail,
        host_context: None,
    });
    y += 1;

    let multi_machine = !machines.is_empty();
    let max_agents_bottom = area.y + (area.height / 2).max(4);
    if agents.is_empty() {
        if y < max_agents_bottom && y < area.bottom() {
            buf.set_stringn(
                area.x + 1,
                y,
                "No agents detected",
                usize::from(inner_w.saturating_sub(2)),
                theme.pair(Role::TextFaint, bg),
            );
            y += 1;
        }
    } else {
        for agent in agents {
            if y >= max_agents_bottom || y >= area.bottom().saturating_sub(3) {
                break;
            }
            let nav_idx = out.nav_actions.len();
            let action = RailHit::Agent {
                tab: agent.tab,
                pane: agent.pane,
            };
            out.nav_actions.push(action.clone());

            let is_nav = navigate_cursor == Some(nav_idx);
            let row_bg = if is_nav || agent.active {
                Role::SelectionBg
            } else {
                bg
            };
            let row_fg = if is_nav || agent.active {
                Role::SelectionFg
            } else {
                Role::Text
            };
            let row_rect = Rect::new(area.x, y, inner_w, 1);
            buf.set_style(row_rect, theme.pair(row_fg, row_bg));

            let dot = agent.state.indicator(distinct_symbols);
            buf.set_stringn(
                area.x + 1,
                y,
                dot,
                2,
                theme.pair(agent.state.role(), row_bg),
            );
            let title = if multi_machine {
                format!("{} · {}", agent.agent_name, agent.machine)
            } else {
                format!("{} · {}", agent.agent_name, agent.pane_label)
            };
            buf.set_stringn(
                area.x + 3,
                y,
                title,
                usize::from(inner_w.saturating_sub(4)),
                theme.pair(row_fg, row_bg),
            );
            out.hits.push(RailRowHit {
                rect: row_rect,
                action,
                host_context: None,
            });
            y += 1;
        }
    }

    if y >= area.bottom().saturating_sub(2) {
        return out;
    }

    // ── Divider ──
    if inner_w > 2 {
        buf.set_stringn(
            area.x + 1,
            y,
            "─".repeat(usize::from(inner_w - 2)),
            usize::from(inner_w - 2),
            theme.pair(Role::Border, bg),
        );
    }
    y += 1;

    // ── MACHINES section header ──
    let online_remote = machines.iter().filter(|m| m.status.is_online()).count();
    let machines_heading = if machines.is_empty() {
        " MACHINES".to_owned()
    } else {
        format!(" MACHINES ({}/{})", online_remote + 1, machines.len() + 1)
    };
    buf.set_stringn(
        area.x,
        y,
        machines_heading,
        usize::from(inner_w.saturating_sub(3)),
        theme
            .pair(Role::SidebarHeading, bg)
            .add_modifier(Modifier::BOLD),
    );
    let add_rect = Rect::new(area.x + inner_w.saturating_sub(3), y, 3, 1);
    buf.set_stringn(
        add_rect.x,
        add_rect.y,
        " + ",
        3,
        theme.pair(Role::Accent, bg).add_modifier(Modifier::BOLD),
    );
    out.hits.push(RailRowHit {
        rect: add_rect,
        action: RailHit::AddMachine,
        host_context: None,
    });
    y += 1;

    if y >= area.bottom() {
        return out;
    }

    // Local machine row + collapsible local tabs tree
    {
        let local_collapsed = collapsed_machines.contains("__local__");
        let chevron = if local_collapsed { "▸" } else { "▾" };
        let nav_idx = out.nav_actions.len();
        out.nav_actions.push(RailHit::SpawnLocal);
        let is_nav = navigate_cursor == Some(nav_idx);
        let row_bg = if is_nav { Role::SelectionBg } else { bg };
        let row_fg = if is_nav {
            Role::SelectionFg
        } else {
            Role::Text
        };
        let row_rect = Rect::new(area.x, y, inner_w, 1);
        buf.set_style(row_rect, theme.pair(row_fg, row_bg));
        buf.set_stringn(
            area.x + 1,
            y,
            chevron,
            1,
            theme.pair(Role::TextMuted, row_bg),
        );
        buf.set_stringn(area.x + 2, y, "●", 1, theme.pair(Role::Success, row_bg));
        buf.set_stringn(
            area.x + 4,
            y,
            format!("Local ({local_panes})"),
            usize::from(inner_w.saturating_sub(5)),
            theme.pair(row_fg, row_bg),
        );
        out.hits.push(RailRowHit {
            rect: Rect::new(area.x, y, 2, 1),
            action: RailHit::ToggleMachineCollapse("__local__".into()),
            host_context: None,
        });
        out.hits.push(RailRowHit {
            rect: Rect::new(area.x + 2, y, inner_w.saturating_sub(2), 1),
            action: RailHit::SpawnLocal,
            host_context: None,
        });
        y += 1;

        if !local_collapsed {
            for tab in local_tabs {
                if y >= area.bottom() {
                    break;
                }
                let nav_idx = out.nav_actions.len();
                let action = RailHit::SelectTab(tab.tab);
                out.nav_actions.push(action.clone());
                let is_nav = navigate_cursor == Some(nav_idx);
                let tab_bg = if is_nav || tab.active {
                    Role::SelectionBg
                } else {
                    bg
                };
                let tab_fg = if is_nav || tab.active {
                    Role::SelectionFg
                } else {
                    Role::TextMuted
                };
                let tab_rect = Rect::new(area.x, y, inner_w, 1);
                buf.set_style(tab_rect, theme.pair(tab_fg, tab_bg));
                let dot_x = area.x + 3;
                if let Some(st) = tab.state {
                    buf.set_stringn(
                        dot_x,
                        y,
                        st.indicator(distinct_symbols),
                        1,
                        theme.pair(st.role(), tab_bg),
                    );
                } else {
                    buf.set_stringn(
                        dot_x,
                        y,
                        if tab.active { "▸" } else { "·" },
                        1,
                        theme.pair(tab_fg, tab_bg),
                    );
                }
                let text = format!("{} ({})", tab.label, tab.panes);
                buf.set_stringn(
                    dot_x + 2,
                    y,
                    text,
                    usize::from(inner_w.saturating_sub(6)),
                    theme.pair(tab_fg, tab_bg),
                );
                out.hits.push(RailRowHit {
                    rect: tab_rect,
                    action,
                    host_context: None,
                });
                y += 1;
            }
        }
    }

    // Remote machine rows
    for machine in machines {
        if y >= area.bottom() {
            break;
        }
        let collapsed = collapsed_machines.contains(&machine.name);
        let chevron = if collapsed { "▸" } else { "▾" };
        let nav_idx = out.nav_actions.len();
        let spawn_action = RailHit::SpawnRemote(machine.name.clone());
        out.nav_actions.push(spawn_action.clone());

        let is_nav = navigate_cursor == Some(nav_idx);
        let row_bg = if is_nav { Role::SelectionBg } else { bg };
        let row_fg = if is_nav {
            Role::SelectionFg
        } else if machine.status.is_problem() {
            Role::TextMuted
        } else {
            Role::Text
        };
        let row_rect = Rect::new(area.x, y, inner_w, 1);
        buf.set_style(row_rect, theme.pair(row_fg, row_bg));

        // Clickable chevron
        let chev_rect = Rect::new(area.x + 1, y, 2, 1);
        buf.set_stringn(
            chev_rect.x,
            y,
            chevron,
            1,
            theme.pair(Role::TextMuted, row_bg),
        );
        out.hits.push(RailRowHit {
            rect: chev_rect,
            action: RailHit::ToggleMachineCollapse(machine.name.clone()),
            host_context: Some(machine.name.clone()),
        });

        let dot = if machine.status.is_online() {
            "●"
        } else {
            "○"
        };
        buf.set_stringn(
            area.x + 3,
            y,
            dot,
            1,
            theme.pair(machine.status.role(), row_bg),
        );

        let badge = if machine.status.is_online() {
            machine
                .latency_ms
                .map(|ms| format!("{ms}ms"))
                .unwrap_or_else(|| "live".to_owned())
        } else {
            machine.status.badge().to_owned()
        };
        let badge_w = (badge.width() as u16).min(inner_w.saturating_sub(6));
        let name_room = usize::from(inner_w.saturating_sub(badge_w + 6));
        buf.set_stringn(
            area.x + 5,
            y,
            &machine.name,
            name_room,
            theme.pair(row_fg, row_bg),
        );

        let badge_x = area.x + inner_w.saturating_sub(badge_w + 1);
        let badge_rect = Rect::new(badge_x, y, badge_w + 1, 1);
        buf.set_stringn(
            badge_x,
            y,
            &badge,
            usize::from(badge_w),
            theme.pair(machine.status.role(), row_bg),
        );
        if machine.status.is_problem() {
            let err = machine
                .last_error
                .clone()
                .unwrap_or_else(|| format!("{} is {}", machine.name, machine.status.badge()));
            out.hits.push(RailRowHit {
                rect: badge_rect,
                action: RailHit::MachineError {
                    name: machine.name.clone(),
                    error: err,
                },
                host_context: Some(machine.name.clone()),
            });
        }

        // Rest of the row spawns a shell on this machine
        let body_rect = Rect::new(area.x + 3, y, badge_x.saturating_sub(area.x + 3), 1);
        out.hits.push(RailRowHit {
            rect: body_rect,
            action: spawn_action,
            host_context: Some(machine.name.clone()),
        });
        y += 1;

        if !collapsed {
            for sess in remote_sessions.iter().filter(|s| s.host == machine.name) {
                if y >= area.bottom() {
                    break;
                }
                let s_nav_idx = out.nav_actions.len();
                let attach_action = RailHit::AttachRemote {
                    host: sess.host.clone(),
                    session: sess.session.clone(),
                };
                out.nav_actions.push(attach_action.clone());
                let s_nav = navigate_cursor == Some(s_nav_idx);
                let s_bg = if s_nav { Role::SelectionBg } else { bg };
                let s_fg = if s_nav {
                    Role::SelectionFg
                } else if sess.online {
                    Role::TextMuted
                } else {
                    Role::TextFaint
                };
                let s_rect = Rect::new(area.x, y, inner_w, 1);
                buf.set_style(s_rect, theme.pair(s_fg, s_bg));
                let text = format!("   └ {} ({})", sess.label, sess.panes);
                buf.set_stringn(
                    area.x,
                    y,
                    text,
                    usize::from(inner_w.saturating_sub(1)),
                    theme.pair(s_fg, s_bg),
                );
                out.hits.push(RailRowHit {
                    rect: s_rect,
                    action: attach_action,
                    host_context: Some(machine.name.clone()),
                });
                y += 1;
            }
        }
    }

    out
}

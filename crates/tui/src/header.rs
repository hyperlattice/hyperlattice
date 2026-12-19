use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::Command;
use crate::i18n::{self, Key, Language};
use crate::keymap::Keymap;
use crate::layout::Layout;
use crate::model::Model;
use crate::theme::Theme;
use crate::{paths, theme::Role, ui};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug)]
pub enum Msg {
    Mouse(MouseEvent),
}

const SIDEBAR_TOGGLE: &str = "≡";
const GAP: u16 = 2;
const SPAWN_COMMAND: &str = "terminal.spawn";

struct Item {
    rect: Rect,
    line: Line<'static>,
    command: Option<&'static str>,
}

fn usage_meter(model: &Model, theme: &Theme, show_remaining: bool) -> Option<Line<'static>> {
    let session = model.active_session()?;
    let windows = model.usage.get(&session.account)?.windows();
    let mut spans = Vec::new();
    for window in windows {
        if !spans.is_empty() {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            format!("{} ", ui::window_name(&window.label)),
            theme.fg(Role::TextFaint),
        ));
        let (display_pct, _) = ui::usage_display(window.used_pct, show_remaining);
        spans.push(Span::styled(
            format!("{display_pct:.0}%"),
            theme.fg(ui::usage_role(window.used_pct)),
        ));
    }
    (!spans.is_empty()).then(|| Line::from(spans))
}

fn split_hint(
    _layout: &Layout,
    _keymap: &Keymap,
    theme: &Theme,
    lang: Language,
) -> Option<Line<'static>> {
    Some(Line::from(vec![
        Span::styled("/spawn", theme.fg(Role::Accent)),
        Span::styled(
            i18n::t(lang, Key::HeaderAddPaneHint),
            theme.fg(Role::TextFaint),
        ),
    ]))
}

fn panel_close_hint(layout: &Layout, theme: &Theme, lang: Language) -> Option<Line<'static>> {
    layout.terminal.is_some().then(|| {
        Line::from(vec![
            Span::styled("× ", theme.fg(Role::TextMuted)),
            Span::styled(
                i18n::t(lang, Key::HeaderClosePanel),
                theme.fg(Role::TextMuted),
            ),
        ])
    })
}

fn attention_meter(model: &Model, theme: &Theme) -> Option<Line<'static>> {
    let count = model.attention_count();
    (count > 0).then(|| {
        Line::from(vec![
            Span::styled("! ", theme.fg(Role::Warning)),
            Span::styled(count.to_string(), theme.fg(Role::Warning)),
        ])
    })
}

fn right_items(
    model: &Model,
    layout: &Layout,
    keymap: &Keymap,
    theme: &Theme,
    area: Rect,
    show_remaining: bool,
    lang: Language,
) -> Vec<Item> {
    let mut lines: Vec<(Line<'static>, &'static str)> = attention_meter(model, theme)
        .map(|line| (line, "session.nextAttention"))
        .into_iter()
        .chain(usage_meter(model, theme, show_remaining).map(|line| (line, "usage.open")))
        .chain(split_hint(layout, keymap, theme, lang).map(|line| (line, SPAWN_COMMAND)))
        .chain(panel_close_hint(layout, theme, lang).map(|line| (line, "terminal.toggle")))
        .collect();
    let total = |lines: &[(Line<'static>, &'static str)]| {
        lines
            .iter()
            .map(|(line, _)| line.width() as u16 + GAP)
            .sum::<u16>()
    };
    while total(&lines) > area.width / 2 {
        let removable = lines
            .iter()
            .position(|(_, command)| *command != "session.nextAttention")
            .unwrap_or(0);
        lines.remove(removable);
    }
    let mut x = area.right() - total(&lines);
    lines
        .into_iter()
        .map(|(line, command)| {
            let width = line.width() as u16;
            let rect = Rect::new(x, area.y, width, 1);
            x += width + GAP;
            Item {
                rect,
                line,
                command: Some(command),
            }
        })
        .collect()
}

fn left_items(
    model: &Model,
    layout: &Layout,
    theme: &Theme,
    area: Rect,
    limit: u16,
    lang: Language,
) -> Vec<Item> {
    let mut items = Vec::new();
    let mut x = area.x + 1;
    let mut add =
        |text: String, role: Role, bold: bool, command: Option<&'static str>, gap: u16| {
            let width = (text.width() as u16).min(limit.saturating_sub(x));
            if width == 0 {
                return;
            }
            let mut style = theme.fg(role);
            if bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            items.push(Item {
                rect: Rect::new(x, area.y, width, 1),
                line: Line::styled(text, style),
                command,
            });
            x += width + gap;
        };
    if layout.header_sidebar_toggle {
        add(
            SIDEBAR_TOGGLE.into(),
            Role::TextMuted,
            false,
            Some("sidebar.toggle"),
            GAP,
        );
    }
    if !layout.chat_shown {
        add(
            i18n::t(lang, Key::HeaderChatToggle).into(),
            Role::Accent,
            false,
            Some("chat.toggle"),
            GAP,
        );
    }
    if let Some(remote) = &model.remote_node {
        let label = if remote.connected {
            format!("[{}]", remote.name)
        } else {
            format!("[{} reconnecting]", remote.name)
        };
        add(
            label,
            if remote.connected {
                Role::Accent
            } else {
                Role::Warning
            },
            false,
            None,
            GAP,
        );
    }
    if !model.remote_peers.is_empty() {
        let connected = model
            .remote_peers
            .values()
            .filter(|peer| peer.connected)
            .count();
        let offline = model.remote_peers.len() - connected;
        let sessions = model
            .remote_peers
            .values()
            .filter(|peer| peer.connected)
            .map(|peer| peer.sessions.len())
            .sum::<usize>();
        let mut label = format!("[+{connected} nodes");
        if sessions > 0 {
            label.push_str(&format!(" {sessions} chats"));
        }
        if offline > 0 {
            label.push_str(&format!(" {offline} offline"));
        }
        label.push(']');
        add(
            label,
            if offline == 0 {
                Role::Accent
            } else {
                Role::Warning
            },
            false,
            Some("settings.openNodes"),
            GAP,
        );
    }
    let Some(session) = model.active_session() else {
        add("Hyperlattice".into(), Role::HeaderTitle, true, None, GAP);
        return items;
    };
    add(
        hl_core::display_session_title(&session.title, "Untitled chat"),
        Role::HeaderTitle,
        true,
        None,
        GAP,
    );
    if layout.show_project_badge {
        add(
            paths::display(&session.cwd),
            Role::TextFaint,
            false,
            None,
            GAP,
        );
    }
    if let Some(branch) = &session.branch {
        let label = if session.worktree {
            format!("{branch} [wt]")
        } else {
            branch.clone()
        };
        add(label, Role::TextMuted, false, Some("git.branch"), GAP);
    }
    let tags = model.session_tags(session.id);
    if !tags.is_empty() {
        add(
            crate::model::format_tags(tags),
            Role::Accent,
            false,
            Some("session.tag"),
            GAP,
        );
    }
    if let Some(note) = model.session_note(session.id) {
        add(
            note.to_owned(),
            Role::TextMuted,
            false,
            Some("session.note"),
            GAP,
        );
    }
    items
}

fn items(
    model: &Model,
    layout: &Layout,
    keymap: &Keymap,
    theme: &Theme,
    show_remaining: bool,
    lang: Language,
) -> Vec<Item> {
    let area = Rect::new(layout.header.x, layout.header.y, layout.header.width, 1);
    let right = right_items(model, layout, keymap, theme, area, show_remaining, lang);
    let limit = right
        .first()
        .map_or(area.right(), |item| item.rect.x.saturating_sub(GAP));
    let mut all = left_items(model, layout, theme, area, limit, lang);
    all.extend(right);
    all
}

pub fn update(Msg::Mouse(mouse): Msg, cx: &UpdateCx) -> Vec<Action> {
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) || cx.layout.header.is_empty() {
        return Vec::new();
    }
    items(
        cx.model,
        cx.layout,
        cx.keymap,
        cx.theme,
        cx.usage_show_remaining,
        cx.language,
    )
    .into_iter()
    .find(|item| ui::contains(item.rect, mouse.column, mouse.row))
    .and_then(|item| item.command)
    .map(|command| Action::Command(Command::new(command)))
    .into_iter()
    .collect()
}

pub fn view(cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    buf.set_style(area, cx.theme.pair(Role::TextMuted, Role::HeaderBg));
    for item in items(
        cx.model,
        cx.layout,
        cx.keymap,
        cx.theme,
        cx.usage_show_remaining,
        cx.language,
    ) {
        buf.set_line(item.rect.x, item.rect.y, &item.line, item.rect.width);
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{Action, Effect, update};
    use crate::testing::{booted, press, render};
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    fn click(column: u16, row: u16) -> Action {
        Action::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn the_header_toggle_reopens_the_sidebar() {
        let mut state = booted(100, 30);
        assert!(render(&state).starts_with(" ≡  Workspace"));
        let effects = update(&mut state, click(1, 0));
        assert_eq!(effects, vec![Effect::SavePrefs]);
        assert!(render(&state).starts_with(" Chats"));
        press(&mut state, "ctrl+b");
        assert!(render(&state).starts_with(" ≡  Workspace"));
    }

    #[test]
    fn the_header_shows_remote_node_connection_state() {
        let mut state = booted(120, 30);
        let node = hl_core::NodeId::from_u128(42);
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::RemoteNode {
                node,
                name: "earth".into(),
                connected: true,
            }),
        );
        let header = render(&state).lines().next().unwrap().to_owned();
        assert!(header.contains("[earth]"), "{header}");
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::RemoteNode {
                node,
                name: "earth".into(),
                connected: false,
            }),
        );
        let header = render(&state).lines().next().unwrap().to_owned();
        assert!(header.contains("[earth reconnecting]"), "{header}");
    }

    #[test]
    fn the_header_summarizes_federated_peer_nodes() {
        let mut state = booted(140, 30);
        let summary = |index| hl_core::NodeSessionSummary {
            session: hl_core::SessionId::from_u128(index),
            project: hl_core::ProjectId::from_u128(10),
            project_name: "hyperlattice".into(),
            title: format!("remote chat {index}"),
            status: hl_core::SessionStatus::Idle,
            updated_at: chrono::Utc::now(),
        };
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::PeerNode {
                node: hl_core::NodeId::from_u128(1),
                name: "earth".into(),
                connected: true,
                sessions: vec![summary(1), summary(2), summary(3)],
                capabilities: None,
                load: None,
            }),
        );
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::PeerNode {
                node: hl_core::NodeId::from_u128(2),
                name: "mars".into(),
                connected: false,
                sessions: vec![],
                capabilities: None,
                load: None,
            }),
        );
        let header = render(&state).lines().next().unwrap().to_owned();
        assert!(header.contains("[+1 nodes 3 chats 1 offline]"), "{header}");
    }

    #[test]
    fn the_usage_meter_shows_the_active_account_and_opens_the_usage_card() {
        let mut state = booted(120, 30);
        let screen = render(&state);
        let header = screen.lines().next().unwrap();
        assert!(header.contains("5h 40%  Week 55%"));
        let meter = header.chars().take_while(|c| *c != '%').count() as u16;
        update(&mut state, click(meter, 0));
        let screen = render(&state);
        assert!(screen.contains("╭ Accounts & usage"));
        assert!(screen.contains("Tokens    612K last 5h  ·  39M last 7 days"));
        assert!(screen.contains("Reasoning 88K last 5h  ·  5.2M last 7 days"));
        update(&mut state, click(0, 29));
        assert!(!render(&state).contains("╭ Accounts & usage"));
    }

    #[test]
    fn the_usage_meter_can_show_remaining_allowance() {
        let prefs = crate::prefs::Prefs {
            usage_show_remaining: true,
            save_prompt_history: false,
            ..crate::prefs::Prefs::default()
        };
        let state = crate::testing::booted_with_prefs(120, 30, prefs);
        let header = render(&state).lines().next().unwrap().to_owned();
        assert!(header.contains("5h 60%  Week 45%"), "{header}");
    }

    #[test]
    fn the_header_has_no_buttons_that_repeat_keyboard_shortcuts() {
        let state = booted(160, 30);
        let screen = render(&state);
        let header = screen.lines().next().unwrap();
        assert!(header.contains("Week 55%"), "{header}");
        for button in ["+ New", "Search", "?"] {
            assert!(!header.contains(button), "{header}");
        }
    }

    #[test]
    fn the_top_right_tells_how_to_spawn_and_clicking_it_spawns_a_shell() {
        let mut state = booted(160, 30);
        let screen = render(&state);
        let header = screen.lines().next().unwrap();
        assert!(
            header.trim_end().ends_with("/spawn to add a pane"),
            "{header}"
        );
        let hint = header.find("/spawn").unwrap() as u16;
        update(&mut state, click(hint, 0));
        let screen = render(&state);
        assert!(screen.contains("Shell 1"), "{screen}");
        let header = screen.lines().next().unwrap().to_owned();
        assert!(header.contains("/spawn to add a pane"), "{header}");
        assert!(header.contains("× Close panel"), "{header}");
        let close_col = header.chars().take_while(|&c| c != '×').count() as u16;
        update(&mut state, click(close_col, 0));
        assert!(!render(&state).contains("Shell 1"));
    }
}

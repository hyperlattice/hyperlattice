use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::model::Model;
use crate::picker::{Kind, Purpose, Spec};
use crate::theme::Role;
use crate::transcript::Item;
use crate::{composer, ui};
use hl_core::{EngineCommand, Notice, NoticeLevel, SessionId};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    Default,
    NoTools,
    UserOnly,
    LabeledOnly,
    All,
}

impl Filter {
    const ALL: [Self; 5] = [
        Self::Default,
        Self::NoTools,
        Self::UserOnly,
        Self::LabeledOnly,
        Self::All,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::NoTools => "no-tools",
            Self::UserOnly => "user-only",
            Self::LabeledOnly => "labeled",
            Self::All => "all",
        }
    }

    fn toggle(self, target: Self) -> Self {
        if self == target {
            Self::Default
        } else {
            target
        }
    }

    fn cycle(self, forward: bool) -> Self {
        let index = Self::ALL.iter().position(|&item| item == self).unwrap_or(0);
        let len = Self::ALL.len();
        let next = if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        };
        Self::ALL[next]
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: bool,
    cursor: usize,
    filter: Filter,
    show_timestamps: bool,
    folded_turns: HashSet<usize>,
    labels: HashMap<(SessionId, usize), String>,
    revision: u64,
    nodes_cache: std::cell::RefCell<Option<NodesCache>>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Picked { tag: String, value: String },
    SessionChanged,
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new(
        "session.tree",
        "Session: navigate conversation tree and branches",
    )]
}

pub fn captures_input(state: &State) -> bool {
    state.open
}

#[derive(Clone, Debug, PartialEq)]
struct NodesKey {
    session: Option<SessionId>,
    transcript: Option<(u64, u64)>,
    session_order: u64,
    tree: u64,
}

#[derive(Clone, Debug)]
struct NodesCache {
    key: NodesKey,
    nodes: Rc<Vec<Node>>,
}

#[derive(Clone, Debug)]
enum NodeKind {
    User,
    Assistant,
    Tool,
    Thought,
    Compacted,
    BranchSession { session: SessionId },
}

#[derive(Clone, Debug)]
struct Node {
    item_index: usize,
    turn: usize,
    kind: NodeKind,
    preview: String,
    folded: bool,
}

fn nodes(state: &State, model: &Model) -> Rc<Vec<Node>> {
    let session_id = model.active;
    let transcript_key = session_id
        .and_then(|session| model.transcripts.get(&session))
        .map(crate::transcript::Transcript::cache_key);
    let key = NodesKey {
        session: session_id,
        transcript: transcript_key,
        session_order: model.session_order_revision(),
        tree: state.revision,
    };
    if let Some(cache) = state.nodes_cache.borrow().as_ref()
        && cache.key == key
    {
        return Rc::clone(&cache.nodes);
    }
    let Some(session) = model.active_session() else {
        let nodes = Rc::new(Vec::new());
        *state.nodes_cache.borrow_mut() = Some(NodesCache {
            key,
            nodes: Rc::clone(&nodes),
        });
        return nodes;
    };
    let mut out = Vec::new();
    let mut current_turn: usize = 0;
    let mut has_turn = false;
    if let Some(transcript) = model.transcripts.get(&session.id) {
        for (idx, item) in transcript.items.iter().enumerate() {
            let (kind, preview, is_tool, is_user) = match item {
                Item::User(text) => {
                    if has_turn {
                        current_turn += 1;
                    } else {
                        has_turn = true;
                    }
                    (NodeKind::User, first_line(text, 56), false, true)
                }
                Item::Assistant(text) => (NodeKind::Assistant, first_line(text, 56), false, false),
                Item::Tool(call) => (NodeKind::Tool, format!("tool: {}", call.title), true, false),
                Item::Thought(text) => (
                    NodeKind::Thought,
                    format!("thinking: {}", first_line(text, 48)),
                    true,
                    false,
                ),
                Item::Compacted { summary, .. } => (
                    NodeKind::Compacted,
                    format!("compacted: {}", first_line(summary, 46)),
                    false,
                    false,
                ),
                _ => continue,
            };
            if !is_user && state.folded_turns.contains(&current_turn) {
                continue;
            }
            let labeled = state.labels.contains_key(&(session.id, idx));
            let visible = match state.filter {
                Filter::Default | Filter::NoTools => !is_tool,
                Filter::UserOnly => is_user,
                Filter::LabeledOnly => labeled,
                Filter::All => true,
            };
            if !visible {
                continue;
            }
            out.push(Node {
                item_index: idx,
                turn: current_turn,
                kind,
                preview,
                folded: is_user && state.folded_turns.contains(&current_turn),
            });
        }
    }
    let root_parent = session.parent.unwrap_or(session.id);
    for candidate in model.sessions() {
        if candidate.id == session.id || candidate.archived {
            continue;
        }
        let related = candidate.parent == Some(session.id)
            || candidate.id == root_parent
            || candidate.parent == Some(root_parent);
        if related && state.filter != Filter::LabeledOnly {
            let relation = if candidate.parent == Some(session.id) {
                "child branch"
            } else if candidate.id == root_parent {
                "parent session"
            } else {
                "sibling branch"
            };
            out.push(Node {
                item_index: usize::MAX,
                turn: current_turn,
                kind: NodeKind::BranchSession {
                    session: candidate.id,
                },
                preview: format!("{relation}: {}", candidate.title),
                folded: false,
            });
        }
    }
    let nodes = Rc::new(out);
    *state.nodes_cache.borrow_mut() = Some(NodesCache {
        key,
        nodes: Rc::clone(&nodes),
    });
    nodes
}

fn copy_text(node: &Node, model: &Model) -> Option<String> {
    if let NodeKind::BranchSession { session } = node.kind {
        return model.session(session).map(|meta| meta.title.clone());
    }
    let session = model.active_session()?;
    let item = model
        .transcripts
        .get(&session.id)?
        .items
        .get(node.item_index)?;
    match item {
        Item::User(text) | Item::Assistant(text) | Item::Thought(text) => Some(text.clone()),
        Item::Tool(call) => Some(call.title.clone()),
        Item::Compacted { summary, .. } => Some(summary.clone()),
        _ => None,
    }
}

fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let clipped: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        format!("{clipped}…")
    } else {
        clipped
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::SessionChanged => {
            state.open = false;
            state.cursor = 0;
            state.folded_turns.clear();
            state.revision += 1;
            Vec::new()
        }
        Msg::Command(command) if command.id == "session.tree" => {
            state.open = true;
            let list = nodes(state, cx.model);
            state.cursor = list.len().saturating_sub(1);
            Vec::new()
        }
        Msg::Command(_) => Vec::new(),
        Msg::Picked { tag, value } => {
            if let Some(index_str) = tag.strip_prefix("label:")
                && let Ok(item_index) = index_str.parse::<usize>()
                && let Some(session) = cx.model.active
            {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    state.labels.remove(&(session, item_index));
                    state.revision += 1;
                } else {
                    state
                        .labels
                        .insert((session, item_index), trimmed.to_owned());
                    state.revision += 1;
                }
            }
            Vec::new()
        }
        Msg::Mouse(mouse) => {
            if !state.open {
                return Vec::new();
            }
            let list = nodes(state, cx.model);
            let limit = list.len().saturating_sub(1);
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    state.cursor = state.cursor.saturating_sub(3).min(limit);
                }
                MouseEventKind::ScrollDown => {
                    state.cursor = (state.cursor + 3).min(limit);
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let inner = cx.layout.area.inner(Margin::new(1, 1));
                    let body = body_rect(inner);
                    if ui::contains(body, mouse.column, mouse.row) {
                        let first = first_visible(state.cursor.min(limit), body);
                        let index = first + usize::from(mouse.row - body.y);
                        if index <= limit {
                            state.cursor = index;
                        }
                    }
                }
                _ => {}
            }
            Vec::new()
        }
        Msg::Key(key) => {
            if !state.open {
                return Vec::new();
            }
            let list = nodes(state, cx.model);
            let limit = list.len().saturating_sub(1);
            state.cursor = state.cursor.min(limit);
            match key.code {
                KeyCode::Esc => {
                    state.open = false;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    state.cursor = state.cursor.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                    state.cursor = (state.cursor + 1).min(limit);
                }
                KeyCode::PageUp => {
                    state.cursor = state.cursor.saturating_sub(8);
                }
                KeyCode::PageDown => {
                    state.cursor = (state.cursor + 8).min(limit);
                }
                KeyCode::Home => state.cursor = 0,
                KeyCode::End => state.cursor = limit,
                KeyCode::Left => {
                    if let Some(node) = list.get(state.cursor) {
                        if matches!(node.kind, NodeKind::User) {
                            state.folded_turns.insert(node.turn);
                            state.revision += 1;
                        } else if let Some(parent_idx) = list[..state.cursor]
                            .iter()
                            .rposition(|n| matches!(n.kind, NodeKind::User) && n.turn == node.turn)
                        {
                            state.cursor = parent_idx;
                        }
                    }
                }
                KeyCode::Right => {
                    if let Some(node) = list.get(state.cursor) {
                        if state.folded_turns.remove(&node.turn) {
                            state.revision += 1;
                        } else if let Some(next_idx) = list[state.cursor + 1..]
                            .iter()
                            .position(|n| matches!(n.kind, NodeKind::User))
                        {
                            state.cursor = state.cursor + 1 + next_idx;
                        }
                    }
                }
                KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => {
                    state.filter = Filter::Default;
                    state.revision += 1;
                }
                KeyCode::Char('t') if key.modifiers == KeyModifiers::CONTROL => {
                    state.filter = state.filter.toggle(Filter::NoTools);
                    state.revision += 1;
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                    state.filter = state.filter.toggle(Filter::UserOnly);
                    state.revision += 1;
                }
                KeyCode::Char('l') if key.modifiers == KeyModifiers::CONTROL => {
                    state.filter = state.filter.toggle(Filter::LabeledOnly);
                    state.revision += 1;
                }
                KeyCode::Char('a') if key.modifiers == KeyModifiers::CONTROL => {
                    state.filter = state.filter.toggle(Filter::All);
                    state.revision += 1;
                }
                KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => {
                    state.filter = state.filter.cycle(true);
                    state.revision += 1;
                }
                KeyCode::Char('o')
                    if key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT) =>
                {
                    state.filter = state.filter.cycle(false);
                    state.revision += 1;
                }
                KeyCode::Char('T') | KeyCode::Char('t')
                    if key.code == KeyCode::Char('T') || key.modifiers == KeyModifiers::SHIFT =>
                {
                    state.show_timestamps = !state.show_timestamps;
                }
                KeyCode::Char('L') | KeyCode::Char('l')
                    if key.code == KeyCode::Char('L') || key.modifiers == KeyModifiers::SHIFT =>
                {
                    if let Some(session) = cx.model.active
                        && let Some(node) = list.get(state.cursor)
                        && node.item_index != usize::MAX
                    {
                        let initial = state
                            .labels
                            .get(&(session, node.item_index))
                            .cloned()
                            .unwrap_or_default();
                        return vec![Action::OpenPicker(Spec {
                            title: "Label tree node (blank clears)".into(),
                            kind: Kind::Input { initial },
                            purpose: Purpose::Module {
                                owner: "tree",
                                tag: format!("label:{}", node.item_index),
                            },
                        })];
                    }
                }
                KeyCode::Char('x') if key.modifiers == KeyModifiers::CONTROL => {
                    if let Some(text) = list
                        .get(state.cursor)
                        .and_then(|node| copy_text(node, cx.model))
                    {
                        return vec![
                            Action::Effect(Effect::CopyText(text)),
                            Action::Notify(Notice {
                                level: NoticeLevel::Success,
                                text: "Copied selected tree entry.".into(),
                            }),
                        ];
                    }
                }
                KeyCode::Enter => {
                    if let Some(node) = list.get(state.cursor).cloned() {
                        state.open = false;
                        return activate(node, cx);
                    }
                }
                _ => {}
            }
            Vec::new()
        }
    }
}

fn activate(node: Node, cx: &UpdateCx) -> Vec<Action> {
    match node.kind {
        NodeKind::BranchSession { session } => vec![Action::SelectSession(session)],
        NodeKind::User => {
            let Some(session) = cx.model.active else {
                return Vec::new();
            };
            let Some(text) = copy_text(&node, cx.model) else {
                return Vec::new();
            };
            vec![
                Action::Effect(Effect::Engine(EngineCommand::ForkSession {
                    session,
                    at_turn: Some(node.turn),
                })),
                Action::Composer(composer::Msg::SetText(text)),
                Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: format!(
                        "Branched before turn {}. Edit the prompt and press Enter.",
                        node.turn + 1
                    ),
                }),
            ]
        }
        NodeKind::Assistant | NodeKind::Tool | NodeKind::Thought | NodeKind::Compacted => {
            let Some(session) = cx.model.active else {
                return Vec::new();
            };
            vec![
                Action::Effect(Effect::Engine(EngineCommand::ForkSession {
                    session,
                    at_turn: Some(node.turn + 1),
                })),
                Action::Notify(Notice {
                    level: NoticeLevel::Info,
                    text: format!("Branched after turn {}.", node.turn + 1),
                }),
            ]
        }
    }
}

fn body_rect(inner: Rect) -> Rect {
    let header = inner.height.min(2);
    Rect::new(
        inner.x,
        inner.y + header,
        inner.width,
        inner.height.saturating_sub(header + 1),
    )
}

fn first_visible(cursor: usize, area: Rect) -> usize {
    (cursor + 1).saturating_sub(usize::from(area.height))
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if !state.open {
        return;
    }
    let title = format!("Session Tree [filter: {}]", state.filter.label());
    let Some(inner) = ui::panel(area, buf, &title, cx.theme) else {
        return;
    };
    let width = usize::from(inner.width);
    let session_title = cx
        .model
        .active_session()
        .map_or("No session", |meta| meta.title.as_str());
    let header = format!(
        " {session_title}  ·  Filters: Ctrl+D default · Ctrl+U user · Ctrl+L labeled · Ctrl+A all · Ctrl+O cycle"
    );
    buf.set_stringn(inner.x, inner.y, header, width, cx.theme.fg(Role::Accent));
    if inner.height > 1 {
        buf.set_stringn(
            inner.x,
            inner.y + 1,
            "─".repeat(width),
            width,
            cx.theme.fg(Role::Border),
        );
    }
    let body = body_rect(inner);
    let list = nodes(state, cx.model);
    if list.is_empty() && !body.is_empty() {
        buf.set_stringn(
            body.x + 1,
            body.y,
            "No entries match the current tree filter.",
            usize::from(body.width.saturating_sub(1)),
            cx.theme.fg(Role::TextMuted),
        );
    } else if !body.is_empty() {
        let cursor = state.cursor.min(list.len().saturating_sub(1));
        let first = first_visible(cursor, body);
        let active_id = cx.model.active;
        for (y, (index, node)) in (body.y..body.bottom()).zip(list.iter().enumerate().skip(first)) {
            let selected = index == cursor;
            let role = match node.kind {
                NodeKind::User => Role::Accent,
                NodeKind::Assistant => Role::Text,
                NodeKind::Tool | NodeKind::Thought => Role::TextMuted,
                NodeKind::Compacted => Role::Info,
                NodeKind::BranchSession { .. } => Role::Success,
            };
            let style = if selected {
                cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
            } else {
                cx.theme.fg(role)
            };
            buf.set_style(Rect::new(body.x, y, body.width, 1), style);
            let branch = match node.kind {
                NodeKind::User if node.folded => "▸ ",
                NodeKind::User => "▾ ",
                NodeKind::BranchSession { .. } => "⎇ ",
                _ => "  ├─ ",
            };
            let tag = match node.kind {
                NodeKind::User => format!("you #{}", node.turn + 1),
                NodeKind::Assistant => "assistant".into(),
                NodeKind::Tool => "tool".into(),
                NodeKind::Thought => "thought".into(),
                NodeKind::Compacted => "compact".into(),
                NodeKind::BranchSession { .. } => "branch".into(),
            };
            let stamp = if state.show_timestamps && node.item_index != usize::MAX {
                format!("[#{}] ", node.item_index + 1)
            } else {
                String::new()
            };
            let bookmark = active_id
                .and_then(|id| state.labels.get(&(id, node.item_index)))
                .map(|label| format!(" [{label}]"))
                .unwrap_or_default();
            let text = format!(" {branch}{stamp}{tag:<10} {}{bookmark}", node.preview);
            buf.set_stringn(body.x, y, text, usize::from(body.width), style);
        }
    }
    if inner.height > 2 {
        buf.set_stringn(
            inner.x + 1,
            inner.bottom() - 1,
            "Enter branch/switch · Left/Right fold · Shift+L label · Shift+T index · Ctrl+X copy · Esc close",
            width.saturating_sub(1),
            cx.theme.fg(Role::TextFaint),
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::app::Effect;
    use crate::testing::{booted, press, render, type_text};
    use hl_core::EngineCommand;

    #[test]
    fn session_tree_nodes_cache_follows_transcript_revisions() {
        let mut state = booted(120, 30);
        let session = state.model.active.unwrap();
        let tree = crate::tree::State::default();
        let first = super::nodes(&tree, &state.model);
        let cached = super::nodes(&tree, &state.model);
        assert!(std::rc::Rc::ptr_eq(&first, &cached));
        state
            .model
            .transcripts
            .entry(session)
            .or_default()
            .apply(&hl_core::AgentEvent::UserMessage("another turn".into()));
        let updated = super::nodes(&tree, &state.model);
        assert!(!std::rc::Rc::ptr_eq(&first, &updated));
        assert_eq!(updated.len(), first.len() + 1);
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_session_tree_nodes() {
        let mut state = booted(120, 30);
        let session = state.model.active.unwrap();
        let transcript = state.model.transcripts.entry(session).or_default();
        for index in 0..200 {
            transcript.items.push(crate::transcript::Item::User(format!(
                "user turn {index} {}",
                "large transcript text ".repeat(400)
            )));
            transcript
                .items
                .push(crate::transcript::Item::Assistant(format!(
                    "assistant turn {index} {}",
                    "large transcript text ".repeat(400)
                )));
        }
        let tree = crate::tree::State::default();
        let iterations = 100;
        let mut count = 0;
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            tree.nodes_cache.borrow_mut().take();
            count += super::nodes(&tree, &state.model).len();
        }
        let cold_elapsed = start.elapsed();
        let start = std::time::Instant::now();
        for _ in 0..iterations {
            count += super::nodes(&tree, &state.model).len();
        }
        let cached_elapsed = start.elapsed();
        println!(
            "tree-nodes cold: {:.2} builds/s; cached: {:.2} lookups/s ({iterations} iterations, {count} node reads)",
            iterations as f64 / cold_elapsed.as_secs_f64(),
            iterations as f64 / cached_elapsed.as_secs_f64()
        );
    }

    #[test]
    fn session_tree_filters_labels_copies_and_branches_from_turns() {
        let mut state = booted(120, 30);
        crate::testing::select_session(&mut state, "refactor-db");
        let session = state.model.active.unwrap();

        type_text(&mut state, "/tree");
        press(&mut state, "enter");
        let screen = render(&state);
        assert!(screen.contains("Session Tree [filter: default]"));
        assert!(screen.contains("split the db module"));

        press(&mut state, "ctrl+u");
        assert!(render(&state).contains("Session Tree [filter: user-only]"));

        press(&mut state, "shift+l");
        type_text(&mut state, "db-split");
        press(&mut state, "enter");
        assert!(render(&state).contains("[db-split]"));

        press(&mut state, "ctrl+l");
        assert!(render(&state).contains("Session Tree [filter: labeled]"));
        assert!(render(&state).contains("[db-split]"));

        let effects = press(&mut state, "ctrl+x");
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::CopyText(t) if t.contains("split the db module")))
        );

        let effects = press(&mut state, "enter");
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Engine(EngineCommand::ForkSession {
                session: s,
                at_turn: Some(0),
            }) if *s == session
        )));
        assert!(render(&state).contains("split the db module"));
    }
}

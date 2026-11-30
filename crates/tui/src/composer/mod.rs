use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec, Registry};
use crate::layout::{FooterLabels, Layout};
use crate::model::Model;
use crate::picker::{Item, Kind, Purpose, SettingKind, Spec};
use crate::theme::Role;
use crate::ui;
use hl_core::{Attachment, Notice, NoticeLevel, SessionId};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use ratatui::widgets::{Block, Borders, Widget};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Default)]
pub struct State {
    input: String,
    attachments: Vec<Attachment>,
    queues: HashMap<SessionId, VecDeque<Prompt>>,
    drafts: HashMap<SessionId, Prompt>,
    session: Option<SessionId>,
    slash: Option<usize>,
    mention_request: Option<(SessionId, usize)>,
}

#[derive(Clone, Debug)]
struct Prompt {
    text: String,
    attachments: Vec<Attachment>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    SessionChanged,
    SessionRemoved(SessionId),
    Files {
        session: SessionId,
        paths: Vec<String>,
    },
    TurnEnded(SessionId),
    Attach(Attachment),
    Picked {
        tag: String,
        value: String,
    },
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("composer.clear", "Composer: clear the input"),
        ("composer.paste", "Composer: paste from the clipboard"),
        (
            "composer.account",
            "Composer: choose an account for a new session",
        ),
        ("composer.model", "Composer: choose a model"),
        ("composer.effort", "Composer: choose a reasoning level"),
        ("composer.mode", "Composer: choose an interaction mode"),
        ("composer.permission", "Composer: choose a permission mode"),
        ("composer.slash", "Composer: open slash commands"),
        ("composer.mention", "Composer: mention a project file"),
    ]
    .into_iter()
    .map(|(id, title)| CommandSpec::new(id, title))
    .collect()
}

pub fn captures_input(state: &State) -> bool {
    state.slash.is_some()
}

pub fn is_empty(state: &State) -> bool {
    state.input.is_empty() && state.attachments.is_empty()
}

pub fn height(state: &State) -> u16 {
    let lines = state.input.split('\n').count() + usize::from(!state.attachments.is_empty());
    u16::try_from(lines).unwrap_or(u16::MAX)
}

pub fn queued(state: &State, session: SessionId) -> usize {
    state.queues.get(&session).map_or(0, VecDeque::len)
}

fn submit(session: SessionId, prompt: Prompt) -> Action {
    Action::SubmitPrompt {
        session,
        text: prompt.text,
        attachments: prompt.attachments,
    }
}

fn send(state: &mut State, cx: &UpdateCx, text: String) -> Vec<Action> {
    let Some(session) = cx.model.active else {
        return Vec::new();
    };
    if text.is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    let prompt = Prompt {
        text,
        attachments: std::mem::take(&mut state.attachments),
    };
    state.input.clear();
    state.slash = None;
    state.mention_request = None;
    if cx.model.turn_running(session) {
        state.queues.entry(session).or_default().push_back(prompt);
        Vec::new()
    } else {
        vec![submit(session, prompt)]
    }
}

fn configure(cx: &UpdateCx, kind: SettingKind, title: &str) -> Vec<Action> {
    let Some(session) = cx.model.active_session() else {
        return Vec::new();
    };
    let items: Vec<Item> = cx
        .model
        .capabilities
        .get(&session.account)
        .map(|caps| match kind {
            SettingKind::Model => caps
                .models
                .iter()
                .map(|item| Item::new(&item.id, &item.label))
                .collect(),
            SettingKind::Effort => caps
                .efforts
                .iter()
                .map(|value| Item::new(value, value))
                .collect(),
            SettingKind::Mode => caps
                .modes
                .iter()
                .map(|item| Item::new(&item.id, &item.label))
                .collect(),
            SettingKind::Permission => caps
                .permission_modes
                .iter()
                .map(|item| Item::new(&item.id, &item.label))
                .collect(),
        })
        .unwrap_or_default();
    if items.is_empty() {
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: format!("{title} has no options for this account."),
        })];
    }
    vec![Action::OpenPicker(Spec {
        title: title.into(),
        kind: Kind::List(items),
        purpose: Purpose::SessionSetting {
            session: session.id,
            kind,
        },
    })]
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "composer.clear" => {
                state.input.clear();
                state.attachments.clear();
                state.slash = None;
                state.mention_request = None;
            }
            "composer.paste" => return vec![Action::Effect(Effect::ReadClipboard)],
            "composer.account" => return vec![Action::Command(Command::new("session.new"))],
            "composer.model" => return configure(cx, SettingKind::Model, "Model"),
            "composer.effort" => return configure(cx, SettingKind::Effort, "Reasoning level"),
            "composer.mode" => return configure(cx, SettingKind::Mode, "Interaction mode"),
            "composer.permission" => {
                return configure(cx, SettingKind::Permission, "Permission mode");
            }
            "composer.mention" => {
                if let Some(session) = cx.model.active_session()
                    && cx
                        .model
                        .capabilities
                        .get(&session.account)
                        .is_some_and(|caps| caps.mentions)
                {
                    if !state.input.ends_with('@') {
                        state.input.push('@');
                    }
                    state.mention_request = Some((session.id, state.input.len()));
                    return vec![
                        Action::Focus(Focus::Composer),
                        Action::Effect(Effect::ListProjectFiles {
                            session: session.id,
                            cwd: session.cwd.clone(),
                        }),
                    ];
                }
            }
            "composer.slash" => {
                if let Some(name) = command.arg {
                    return send(state, cx, format!("/{name}"));
                }
                if is_empty(state) {
                    state.input.push('/');
                    state.slash = Some(0);
                    return vec![Action::Focus(Focus::Composer)];
                }
            }
            _ => {}
        },
        Msg::SessionChanged => {
            if state.session != cx.model.active {
                let draft = Prompt {
                    text: std::mem::take(&mut state.input),
                    attachments: std::mem::take(&mut state.attachments),
                };
                if let Some(session) = state.session
                    && (!draft.text.is_empty() || !draft.attachments.is_empty())
                {
                    state.drafts.insert(session, draft);
                }
                state.session = cx.model.active;
                if let Some(session) = state.session
                    && let Some(draft) = state.drafts.remove(&session)
                {
                    state.input = draft.text;
                    state.attachments = draft.attachments;
                }
            }
            state.slash = None;
            state.mention_request = None;
        }
        Msg::SessionRemoved(session) => {
            state.queues.remove(&session);
            state.drafts.remove(&session);
            if state.session == Some(session) {
                state.input.clear();
                state.attachments.clear();
                state.slash = None;
                state.mention_request = None;
                state.session = None;
            }
        }
        Msg::Files { session, paths }
            if cx.model.active == Some(session)
                && let Some((requested, start)) = state.mention_request
                && requested == session =>
        {
            state.mention_request = None;
            let Some(query) = state
                .input
                .get(start - 1..)
                .and_then(|tail| tail.strip_prefix('@'))
                .filter(|query| !query.contains(char::is_whitespace))
            else {
                return Vec::new();
            };
            let initial = query.to_owned();
            state.input.truncate(start);
            return vec![Action::OpenPicker(Spec {
                title: "Mention a project file".into(),
                kind: Kind::Search {
                    items: paths
                        .into_iter()
                        .map(|path| Item::new(path.clone(), path))
                        .collect(),
                    initial,
                },
                purpose: Purpose::Module {
                    owner: "composer",
                    tag: "mention".into(),
                },
            })];
        }
        Msg::Files { .. } => {}
        Msg::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
            if let Some(selected) = state.slash {
                let entries = slash_entries(state, cx.model, cx.commands);
                let panel = slash_bounds(cx.layout, entries.len());
                let inner = panel.inner(Margin::new(1, 1));
                if ui::contains(inner, mouse.column, mouse.row) {
                    let index = slash_start(selected, inner) + usize::from(mouse.row - inner.y);
                    return choose_slash(state, entries, index);
                }
                state.slash = None;
            }
            if ui::contains(cx.layout.footer, mouse.column, mouse.row) {
                return controls(cx.model, cx.layout.footer_labels, cx.layout.footer.width)
                    .into_iter()
                    .scan(cx.layout.footer.x, |x, control| {
                        let start = *x;
                        *x += control.width;
                        Some((start..*x, control.command))
                    })
                    .find(|(columns, _)| columns.contains(&mouse.column))
                    .map(|(_, command)| Action::Command(Command::new(command)))
                    .into_iter()
                    .collect();
            }
        }
        Msg::Picked { tag, value }
            if tag == "mention"
                && state.input.ends_with('@')
                && let Some(session) = cx.model.active_session() =>
        {
            state
                .attachments
                .push(Attachment::File(session.cwd.join(PathBuf::from(&value))));
            if value.contains(char::is_whitespace) {
                state.input.push_str(&format!("\"{value}\" "));
            } else {
                state.input.push_str(&value);
                state.input.push(' ');
            }
        }
        Msg::Mouse(_) | Msg::Picked { .. } => {}
        Msg::Attach(attachment) => {
            let supported = cx
                .model
                .active_session()
                .and_then(|session| cx.model.capabilities.get(&session.account))
                .is_some_and(|caps| caps.images);
            if !supported {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Warning,
                    text: "This session does not accept images.".into(),
                })];
            }
            state.attachments.push(attachment);
        }
        Msg::Paste(text) => {
            state
                .input
                .push_str(&text.replace("\r\n", "\n").replace('\r', "\n"));
            state.slash = None;
        }
        Msg::TurnEnded(session) => {
            if let Some(queue) = state.queues.get_mut(&session) {
                let prompt = queue.pop_front();
                if queue.is_empty() {
                    state.queues.remove(&session);
                }
                return prompt
                    .map(|prompt| submit(session, prompt))
                    .into_iter()
                    .collect();
            }
        }
        Msg::Key(key) => {
            if let Some(selected) = state.slash {
                match key.code {
                    KeyCode::Esc => {
                        state.slash = None;
                        return Vec::new();
                    }
                    KeyCode::Up => {
                        state.slash = Some(selected.saturating_sub(1));
                        return Vec::new();
                    }
                    KeyCode::Down => {
                        let count = slash_entries(state, cx.model, cx.commands).len();
                        state.slash = Some((selected + 1).min(count.saturating_sub(1)));
                        return Vec::new();
                    }
                    KeyCode::Enter if key.modifiers.is_empty() => {
                        let entries = slash_entries(state, cx.model, cx.commands);
                        if !entries.is_empty() {
                            return choose_slash(state, entries, selected);
                        }
                    }
                    _ => {}
                }
            }
            match key.code {
                KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                    state.input.push('\n')
                }
                KeyCode::Enter => return send(state, cx, state.input.trim().to_owned()),
                KeyCode::Backspace if state.input.is_empty() => {
                    state.attachments.pop();
                }
                KeyCode::Backspace => {
                    state.input.pop();
                }
                KeyCode::Char(c)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if c == '/' && state.input.is_empty() {
                        state.slash = Some(0);
                    }
                    let mention = c == '@'
                        && state.slash.is_none()
                        && state
                            .input
                            .chars()
                            .next_back()
                            .is_none_or(char::is_whitespace);
                    state.input.push(c);
                    if mention {
                        return vec![Action::Command(Command::new("composer.mention"))];
                    }
                }
                _ => {}
            }
            if state.slash.is_some() {
                state.slash = state
                    .input
                    .strip_prefix('/')
                    .filter(|query| !query.contains(char::is_whitespace))
                    .map(|_| 0);
            }
        }
    }
    Vec::new()
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Composer;
    let block = Block::new()
        .borders(Borders::TOP)
        .border_style(cx.theme.fg(if focused {
            Role::BorderFocus
        } else {
            Role::Border
        }))
        .style(cx.theme.pair(Role::Text, Role::ComposerBg));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.is_empty() {
        return;
    }
    if is_empty(state) {
        buf.set_stringn(
            inner.x,
            inner.y,
            "> Send a message",
            inner.width as usize,
            cx.theme.fg(Role::ComposerPlaceholder),
        );
        return;
    }
    let mut lines: Vec<String> = state.input.split('\n').map(str::to_owned).collect();
    if !state.attachments.is_empty() {
        let count = state.attachments.len();
        lines.push(format!("[{count} attached]"));
    }
    let skip = lines.len().saturating_sub(inner.height as usize);
    for (index, (y, line)) in (inner.y..inner.bottom()).zip(&lines[skip..]).enumerate() {
        let prefix = if index + skip == 0 { "> " } else { "  " };
        let cursor = if focused
            && index + skip + 1 == lines.len() - usize::from(!state.attachments.is_empty())
        {
            "_"
        } else {
            ""
        };
        buf.set_stringn(
            inner.x,
            y,
            format!("{prefix}{line}{cursor}"),
            inner.width as usize,
            cx.theme.fg(Role::Text),
        );
    }
}

pub fn view_footer(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let theme = cx.theme;
    let style = theme.pair(Role::FooterText, Role::ComposerBg);
    buf.set_style(area, style);
    let mut x = area.x;
    for control in controls(cx.model, cx.layout.footer_labels, area.width) {
        if control.width > 0 {
            buf.set_stringn(
                x,
                area.y,
                control.label,
                usize::from(control.width.saturating_sub(1).max(1)),
                style,
            );
            x += control.width;
        }
    }
    let waiting = cx.model.active.map_or(0, |session| queued(state, session));
    if waiting > 0 {
        buf.set_stringn(
            x,
            area.y,
            format!(" {waiting} queued"),
            usize::from(area.right() - x),
            theme.fg(Role::Accent),
        );
    }
}

struct Control {
    command: &'static str,
    label: String,
    width: u16,
}

fn controls(model: &Model, labels: FooterLabels, width: u16) -> Vec<Control> {
    let Some(session) = model.active_session() else {
        return Vec::new();
    };
    let account = model.account(session.account).map(|account| {
        format!(
            "{}/{}",
            account.provider.name().to_lowercase(),
            account.label
        )
    });
    let config = model.configs.get(&session.id);
    let entries = [
        (
            "A",
            account.as_deref().or(Some("Account")),
            "composer.account",
        ),
        (
            "M",
            labels.model.then(|| {
                config
                    .and_then(|cfg| cfg.model.as_deref())
                    .unwrap_or("Model")
            }),
            "composer.model",
        ),
        (
            "R",
            labels.reasoning.then(|| {
                config
                    .and_then(|cfg| cfg.effort.as_deref())
                    .unwrap_or("Reasoning")
            }),
            "composer.effort",
        ),
        (
            "I",
            labels
                .mode
                .then(|| config.and_then(|cfg| cfg.mode.as_deref()).unwrap_or("Mode")),
            "composer.mode",
        ),
        (
            "P",
            Some(
                config
                    .and_then(|cfg| cfg.permission.as_deref())
                    .unwrap_or("Permission"),
            ),
            "composer.permission",
        ),
    ];
    let mut remaining = width;
    entries
        .into_iter()
        .enumerate()
        .map(|(index, (icon, value, command))| {
            let label = value.map_or_else(|| icon.to_owned(), |value| format!("{icon} {value}"));
            let width = u16::try_from(label.width() + 1)
                .unwrap_or(u16::MAX)
                .min(remaining.saturating_sub(2 * (4 - index as u16)).max(1))
                .min(remaining);
            remaining -= width;
            Control {
                command,
                label,
                width,
            }
        })
        .collect()
}

struct SlashEntry {
    name: String,
    title: String,
    command: Command,
}

fn slash_entries(state: &State, model: &Model, registry: &Registry) -> Vec<SlashEntry> {
    let query = state.input.strip_prefix('/').unwrap_or("").to_lowercase();
    let native = model
        .active_session()
        .and_then(|session| model.capabilities.get(&session.account))
        .into_iter()
        .flat_map(|caps| &caps.slash_commands)
        .map(|slash| SlashEntry {
            name: slash.name.clone(),
            title: slash.description.clone(),
            command: Command::with_arg("composer.slash", &slash.name),
        });
    let builtin = registry
        .specs()
        .iter()
        .filter(|spec| {
            !matches!(
                spec.id.as_str(),
                "composer.slash" | "session.select" | "project.select"
            )
        })
        .map(|spec| SlashEntry {
            name: spec.id.clone(),
            title: spec.title.clone(),
            command: Command::new(&spec.id),
        });
    native
        .chain(builtin)
        .filter(|entry| entry.name.to_lowercase().contains(&query))
        .collect()
}

fn choose_slash(state: &mut State, entries: Vec<SlashEntry>, index: usize) -> Vec<Action> {
    let index = index.min(entries.len().saturating_sub(1));
    let Some(entry) = entries.into_iter().nth(index) else {
        return Vec::new();
    };
    state.slash = None;
    state.input.clear();
    vec![Action::Command(entry.command)]
}

fn slash_bounds(layout: &Layout, count: usize) -> Rect {
    let width = layout.composer.width.min(64);
    let height = (count.clamp(1, 8) as u16 + 2).min(layout.composer.y);
    Rect::new(layout.composer.x, layout.composer.y - height, width, height)
}

fn slash_start(selected: usize, inner: Rect) -> usize {
    (selected + 1).saturating_sub(usize::from(inner.height))
}

pub fn view_overlay(state: &State, cx: &ViewCx, _area: Rect, buf: &mut Buffer) {
    let Some(selected) = state.slash else {
        return;
    };
    let entries = slash_entries(state, cx.model, cx.commands);
    let panel = slash_bounds(cx.layout, entries.len());
    if panel.is_empty() {
        return;
    }
    let Some(inner) = ui::panel(panel, buf, "Slash commands", cx.theme) else {
        return;
    };
    if entries.is_empty() {
        buf.set_stringn(
            inner.x,
            inner.y,
            "No commands match",
            inner.width as usize,
            cx.theme.fg(Role::TextMuted),
        );
    }
    let first = slash_start(selected, inner);
    for (index, entry) in entries
        .into_iter()
        .enumerate()
        .skip(first)
        .take(usize::from(inner.height))
    {
        let y = inner.y + (index - first) as u16;
        let style = if index == selected {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        buf.set_stringn(
            inner.x,
            y,
            format!("/{}  {}", entry.name, entry.title),
            inner.width as usize,
            style,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::Msg;
    use crate::app::{Action, Effect, update};
    use crate::clipboard::Clip;
    use crate::testing::{booted, press, render, type_text};
    use hl_core::{AgentEvent, Attachment, EngineCommand, EngineEvent, SessionSetting, StopReason};
    use ratatui::crossterm::event::{MouseEvent, MouseEventKind};

    #[test]
    fn the_footer_opens_the_active_accounts_model_picker() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton};
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let footer = render(&state).lines().last().unwrap().to_owned();
        let model = footer.find("M codex-large").unwrap();
        update(
            &mut state,
            Action::Mouse(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: model as u16,
                row: 29,
                modifiers: KeyModifiers::NONE,
            }),
        );
        assert!(render(&state).contains("codex-small"));
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::SetSessionConfig {
                session: state.model.active.unwrap(),
                setting: SessionSetting::Model("codex-small".into()),
            })]
        );
    }

    #[test]
    fn slash_commands_dispatch_builtins_and_provider_commands() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        type_text(&mut state, "/sidebar.tog");
        assert!(render(&state).contains("/sidebar.toggle"));
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).starts_with(" [=] refactor-db"));
        type_text(&mut state, "/compact");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: state.model.active.unwrap(),
                text: "/compact".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn a_file_mention_and_clipboard_image_stay_with_the_queued_message() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+2");
        let session = state.model.active_session().unwrap().clone();
        type_text(&mut state, "first");
        press(&mut state, "enter");

        assert_eq!(
            type_text(&mut state, "See @"),
            vec![Effect::ListProjectFiles {
                session: session.id,
                cwd: session.cwd.clone(),
            }]
        );
        type_text(&mut state, "au");
        update(
            &mut state,
            Action::Composer(Msg::Files {
                session: session.id,
                paths: vec!["Cargo.lock".into(), "src/auth.rs".into()],
            }),
        );
        type_text(&mut state, "th");
        press(&mut state, "enter");
        let image = Attachment::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3],
        };
        update(&mut state, Action::Clipboard(Clip::Image(image.clone())));
        assert!(render(&state).contains("[2 attached]"));
        assert!(press(&mut state, "enter").is_empty());
        assert!(render(&state).contains("1 queued"));
        assert_eq!(
            update(
                &mut state,
                Action::Engine(EngineEvent::Agent {
                    session: session.id,
                    event: AgentEvent::TurnEnded(StopReason::EndTurn),
                })
            ),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: session.id,
                text: "See @src/auth.rs".into(),
                attachments: vec![Attachment::File(session.cwd.join("src/auth.rs")), image],
            })],
        );
    }
}

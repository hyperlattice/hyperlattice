use crate::app::{Action, Effect, Focus, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec, Registry};
use crate::layout::{FooterLabels, Layout};
use crate::model::Model;
use crate::picker::{Item, Kind, Purpose, SettingKind, Spec};
use crate::prefs::Prefs;
use crate::theme::Role;
use crate::ui;
use chrono::{DateTime, Duration, Utc};
use hl_core::{
    Attachment, EngineCommand, Notice, NoticeLevel, SessionId, SessionSetting, SessionStatus,
};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use ratatui::widgets::{Block, BorderType, Borders, Widget};
use ratatui_textarea::{CursorMove, TextArea, WrapMode};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum VimMode {
    #[default]
    Insert,
    Normal,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    input: TextArea<'static>,
    attachments: Vec<Attachment>,
    queues: HashMap<SessionId, VecDeque<Prompt>>,
    drafts: HashMap<SessionId, Draft>,
    session: Option<SessionId>,
    slash: Option<usize>,
    mention_request: Option<(SessionId, usize, usize)>,
    history: Option<(usize, TextArea<'static>)>,
    vim_enabled: bool,
    vim_mode: VimMode,
    vim_pending: Option<char>,
    last_esc: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug)]
struct Draft {
    input: TextArea<'static>,
    attachments: Vec<Attachment>,
    history: Option<(usize, TextArea<'static>)>,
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
    InsertText(String),
    ExternalEdited(String),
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
        ("composer.cycleMode", "Composer: toggle build / plan mode"),
        ("composer.plan", "Composer: switch to plan mode"),
        ("composer.permission", "Composer: choose a permission mode"),
        ("composer.fast", "Composer: toggle fast mode"),
        ("composer.vim", "Composer: toggle Vim editing mode"),
        (
            "composer.searchHistory",
            "Composer: reverse search prompt history",
        ),
        (
            "composer.externalEditor",
            "Composer: edit prompt in external editor",
        ),
        (
            "composer.steer",
            "Composer: steer the running turn with current input",
        ),
        (
            "composer.popQueued",
            "Composer: edit the last queued prompt",
        ),
        ("composer.slash", "Composer: open slash commands"),
        ("composer.mention", "Composer: mention a project file"),
    ]
    .into_iter()
    .map(|(id, title)| CommandSpec::new(id, title))
    .collect()
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.vim_enabled = prefs.vim_mode;
    state.vim_mode = VimMode::Insert;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.vim_mode = state.vim_enabled;
}

pub fn vim_enabled(state: &State) -> bool {
    state.vim_enabled
}

pub fn is_vim_insert(state: &State) -> bool {
    state.vim_enabled && state.vim_mode == VimMode::Insert
}

pub fn captures_input(state: &State) -> bool {
    state.slash.is_some()
}

pub fn is_empty(state: &State) -> bool {
    state.input.is_empty() && state.attachments.is_empty()
}

pub fn height(state: &State) -> u16 {
    let lines = state.input.lines().len() + usize::from(!state.attachments.is_empty());
    u16::try_from(lines).unwrap_or(u16::MAX)
}

pub(crate) fn wrapped_height(state: &State, width: u16) -> u16 {
    let width = usize::from(width.saturating_sub(4).max(1));
    let extra = state
        .input
        .lines()
        .iter()
        .map(|line| line.width().saturating_sub(1) / width)
        .sum::<usize>();
    height(state).saturating_add(u16::try_from(extra).unwrap_or(u16::MAX))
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
        return vec![Action::Notify(Notice {
            level: NoticeLevel::Info,
            text: "Pick a chat on the left, or start one with Ctrl+N".into(),
        })];
    };
    if text.is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    let prompt = Prompt {
        text,
        attachments: std::mem::take(&mut state.attachments),
    };
    reset_input(state);
    if cx.model.turn_running(session) {
        state.queues.entry(session).or_default().push_back(prompt);
        Vec::new()
    } else {
        vec![submit(session, prompt)]
    }
}

fn is_shell_input(state: &State) -> bool {
    state
        .input
        .lines()
        .first()
        .is_some_and(|line| line.starts_with('!'))
}

fn steer(state: &mut State, cx: &UpdateCx, text: String) -> Vec<Action> {
    let Some(session) = cx.model.active else {
        return Vec::new();
    };
    if text.is_empty() && state.attachments.is_empty() {
        return Vec::new();
    }
    let attachments = std::mem::take(&mut state.attachments);
    reset_input(state);
    if cx.model.turn_running(session) {
        vec![Action::SteerTurn {
            session,
            text,
            attachments,
        }]
    } else {
        vec![Action::SubmitPrompt {
            session,
            text,
            attachments,
        }]
    }
}

fn reset_input(state: &mut State) {
    state.input = TextArea::default();
    state.slash = None;
    state.mention_request = None;
    state.history = None;
    state.vim_pending = None;
}

fn history(state: &mut State, cx: &UpdateCx, older: bool) {
    let Some(transcript) = cx.model.active_transcript() else {
        return;
    };
    let next = match (&state.history, older) {
        (None, true) => 0,
        (Some((index, _)), true) => index + 1,
        (Some((index, _)), false) if *index > 0 => index - 1,
        (_, false) => {
            if let Some((_, draft)) = state.history.take() {
                state.input = draft;
            }
            return;
        }
    };
    if let Some(text) = transcript.user_messages().nth(next) {
        let mut recalled = TextArea::default();
        recalled.insert_str(text);
        let previous = std::mem::replace(&mut state.input, recalled);
        if let Some((index, _)) = &mut state.history {
            *index = next;
        } else {
            state.history = Some((next, previous));
        }
    }
}

fn mention_query(state: &State, row: usize, start: usize) -> Option<String> {
    let cursor = state.input.cursor();
    if cursor.0 != row || cursor.1 <= start {
        return None;
    }
    let mut token = state.input.lines()[row]
        .chars()
        .skip(start)
        .take(cursor.1 - start);
    if token.next()? != '@' {
        return None;
    }
    let query: String = token.collect();
    (!query.contains(char::is_whitespace)).then_some(query)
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
                reset_input(state);
                state.attachments.clear();
            }
            "composer.paste" => return vec![Action::Effect(Effect::ReadClipboard)],
            "composer.account" => return vec![Action::Command(Command::new("session.new"))],
            "composer.model" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty())
                    && let Some(session) = cx.model.active
                {
                    return vec![Action::Effect(Effect::Engine(
                        EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Model(arg.trim().to_owned()),
                        },
                    ))];
                }
                return configure(cx, SettingKind::Model, "Model");
            }
            "composer.effort" => {
                if let Some(arg) = command.arg.filter(|v| !v.trim().is_empty())
                    && let Some(session) = cx.model.active
                {
                    return vec![Action::Effect(Effect::Engine(
                        EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Effort(arg.trim().to_owned()),
                        },
                    ))];
                }
                return configure(cx, SettingKind::Effort, "Reasoning level");
            }
            "composer.mode" => return configure(cx, SettingKind::Mode, "Interaction mode"),
            "composer.plan" => {
                if let Some(session) = cx.model.active {
                    return vec![
                        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Mode("plan".into()),
                        })),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: "Switched to plan mode.".into(),
                        }),
                    ];
                }
            }
            "composer.cycleMode" => {
                if let Some(session) = cx.model.active_session()
                    && let Some(caps) = cx.model.capabilities.get(&session.account)
                    && !caps.modes.is_empty()
                {
                    let current = cx
                        .model
                        .configs
                        .get(&session.id)
                        .and_then(|cfg| cfg.mode.as_deref());
                    let next_idx = current
                        .and_then(|cur| caps.modes.iter().position(|m| m.id == cur))
                        .map_or(0, |i| (i + 1) % caps.modes.len());
                    let next = caps.modes[next_idx].id.clone();
                    return vec![
                        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
                            session: session.id,
                            setting: SessionSetting::Mode(next.clone()),
                        })),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: format!("Interaction mode: {next}"),
                        }),
                    ];
                }
            }
            "composer.permission" => {
                return configure(cx, SettingKind::Permission, "Permission mode");
            }
            "composer.fast" => {
                if let Some(session) = cx.model.active {
                    let current = cx.model.configs.get(&session).is_some_and(|cfg| cfg.fast);
                    let next = !current;
                    return vec![
                        Action::Effect(Effect::Engine(EngineCommand::SetSessionConfig {
                            session,
                            setting: SessionSetting::Fast(next),
                        })),
                        Action::Notify(Notice {
                            level: NoticeLevel::Info,
                            text: if next {
                                "Fast mode enabled.".into()
                            } else {
                                "Fast mode disabled.".into()
                            },
                        }),
                    ];
                }
            }
            "composer.vim" => {
                state.vim_enabled = !state.vim_enabled;
                state.vim_mode = if state.vim_enabled {
                    VimMode::Normal
                } else {
                    VimMode::Insert
                };
                state.vim_pending = None;
                return vec![
                    Action::Effect(Effect::SavePrefs),
                    Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: if state.vim_enabled {
                            "Vim mode enabled (Esc for NORMAL, i for INSERT).".into()
                        } else {
                            "Vim mode disabled.".into()
                        },
                    }),
                ];
            }
            "composer.searchHistory" => {
                let mut seen = Vec::new();
                if let Some(transcript) = cx.model.active_transcript() {
                    for text in transcript.user_messages() {
                        if !seen.iter().any(|item: &String| item == text) {
                            seen.push(text.to_owned());
                        }
                    }
                }
                for transcript in cx.model.transcripts.values() {
                    for text in transcript.user_messages() {
                        if !seen.iter().any(|item: &String| item == text) {
                            seen.push(text.to_owned());
                        }
                    }
                }
                if seen.is_empty() {
                    return vec![Action::Notify(Notice {
                        level: NoticeLevel::Info,
                        text: "No previous prompts to search yet.".into(),
                    })];
                }
                let items = seen
                    .into_iter()
                    .map(|prompt| {
                        let first = prompt.lines().next().unwrap_or(&prompt).to_owned();
                        Item::new(prompt, first)
                    })
                    .collect();
                return vec![Action::OpenPicker(Spec {
                    title: "Reverse search prompt history (Ctrl+R)".into(),
                    kind: Kind::Search {
                        items,
                        initial: String::new(),
                    },
                    purpose: Purpose::Module {
                        owner: "composer",
                        tag: "history".into(),
                    },
                })];
            }
            "composer.externalEditor" => {
                let initial = state.input.lines().join("\n");
                return vec![Action::Effect(Effect::EditInExternalEditor { initial })];
            }
            "composer.steer" => {
                let text = command
                    .arg
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| state.input.lines().join("\n").trim().to_owned());
                return steer(state, cx, text);
            }
            "composer.popQueued" => {
                if let Some(session) = cx.model.active
                    && let Some(queue) = state.queues.get_mut(&session)
                    && let Some(prompt) = queue.pop_back()
                {
                    if queue.is_empty() {
                        state.queues.remove(&session);
                    }
                    state.input = TextArea::default();
                    state.input.insert_str(&prompt.text);
                    state.attachments = prompt.attachments;
                    return vec![Action::Focus(Focus::Composer)];
                }
            }
            "composer.mention" => {
                if let Some(session) = cx.model.active_session()
                    && cx
                        .model
                        .capabilities
                        .get(&session.account)
                        .is_some_and(|caps| caps.mentions)
                {
                    let cursor = state.input.cursor();
                    if cursor.1.checked_sub(1).is_none_or(|before| {
                        state.input.lines()[cursor.0].chars().nth(before) != Some('@')
                    }) {
                        state.input.insert_char('@');
                    }
                    let cursor = state.input.cursor();
                    state.mention_request = Some((session.id, cursor.0, cursor.1 - 1));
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
                    state.input.insert_char('/');
                    state.slash = Some(0);
                    return vec![Action::Focus(Focus::Composer)];
                }
            }
            _ => {}
        },
        Msg::SessionChanged => {
            if state.session != cx.model.active {
                let draft = Draft {
                    input: std::mem::take(&mut state.input),
                    attachments: std::mem::take(&mut state.attachments),
                    history: state.history.take(),
                };
                if let Some(session) = state.session
                    && (!draft.input.is_empty()
                        || !draft.attachments.is_empty()
                        || draft.history.is_some())
                {
                    state.drafts.insert(session, draft);
                }
                state.session = cx.model.active;
                if let Some(session) = state.session
                    && let Some(draft) = state.drafts.remove(&session)
                {
                    state.input = draft.input;
                    state.attachments = draft.attachments;
                    state.history = draft.history;
                }
            }
            state.slash = None;
            state.mention_request = None;
        }
        Msg::SessionRemoved(session) => {
            state.queues.remove(&session);
            state.drafts.remove(&session);
            if state.session == Some(session) {
                reset_input(state);
                state.attachments.clear();
                state.session = None;
            }
        }
        Msg::Files { session, paths }
            if cx.model.active == Some(session)
                && let Some((requested, row, start)) = state.mention_request
                && requested == session =>
        {
            let Some(initial) = mention_query(state, row, start) else {
                state.mention_request = None;
                return Vec::new();
            };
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
                let entries =
                    slash_entries(slash_query(state).unwrap_or(""), cx.model, cx.commands);
                let panel = slash_bounds(cx.layout, entries.len());
                let inner = panel.inner(Margin::new(1, 1));
                if ui::contains(inner, mouse.column, mouse.row) {
                    let index = slash_start(selected, inner) + usize::from(mouse.row - inner.y);
                    return choose_slash(state, entries, index);
                }
                state.slash = None;
            }
            let footer = cx.layout.footer;
            if ui::contains(footer, mouse.column, mouse.row) {
                let pill = u16::try_from(pane_name(cx.focus).len() + 2).unwrap_or(u16::MAX);
                if mouse.column < footer.x.saturating_add(pill) {
                    return vec![Action::Command(Command::new("help.open"))];
                }
                return chips(cx.model, cx.layout.footer_labels, footer)
                    .into_iter()
                    .find(|chip| (chip.x..chip.x + chip.width).contains(&mouse.column))
                    .map(|chip| Action::Command(Command::new(chip.command)))
                    .into_iter()
                    .collect();
            }
        }
        Msg::Picked { tag, value }
            if tag == "mention"
                && let Some((id, row, start)) = state.mention_request.take()
                && let Some(session) =
                    cx.model.active_session().filter(|session| session.id == id)
                && let Some(query) = mention_query(state, row, start) =>
        {
            state
                .attachments
                .push(Attachment::File(session.cwd.join(PathBuf::from(&value))));
            state
                .input
                .move_cursor(CursorMove::Jump(row as u16, (start + 1) as u16));
            state.input.delete_str(query.chars().count());
            let value = if value.contains(char::is_whitespace) {
                format!("\"{value}\" ")
            } else {
                format!("{value} ")
            };
            state.input.insert_str(value);
        }
        Msg::Picked { tag, value } if tag == "history" => {
            state.input = TextArea::default();
            state.input.insert_str(&value);
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::InsertText(text) => {
            state.input.insert_str(&text);
            return vec![Action::Focus(Focus::Composer)];
        }
        Msg::ExternalEdited(text) => {
            state.input = TextArea::default();
            state
                .input
                .insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
            return vec![Action::Focus(Focus::Composer)];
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
                .insert_str(text.replace("\r\n", "\n").replace('\r', "\n"));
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
                        let count =
                            slash_entries(slash_query(state).unwrap_or(""), cx.model, cx.commands)
                                .len();
                        state.slash = Some((selected + 1).min(count.saturating_sub(1)));
                        return Vec::new();
                    }
                    KeyCode::Enter if key.modifiers.is_empty() => {
                        let entries =
                            slash_entries(slash_query(state).unwrap_or(""), cx.model, cx.commands);
                        if !entries.is_empty() {
                            return choose_slash(state, entries, selected);
                        }
                    }
                    _ => {}
                }
            }
            if state.vim_enabled && state.vim_mode == VimMode::Normal && state.slash.is_none() {
                return handle_vim_normal(state, key, cx);
            }
            match key.code {
                KeyCode::Esc if state.vim_enabled && state.vim_mode == VimMode::Insert => {
                    state.vim_mode = VimMode::Normal;
                    state.vim_pending = None;
                    return Vec::new();
                }
                KeyCode::Esc if is_empty(state) => {
                    let now = cx.model.now;
                    if let Some(prev) = state.last_esc
                        && now - prev <= Duration::milliseconds(600)
                    {
                        state.last_esc = None;
                        return vec![Action::Command(Command::new("session.rewind"))];
                    }
                    state.last_esc = Some(now);
                    return Vec::new();
                }
                KeyCode::Enter
                    if key.modifiers == KeyModifiers::ALT
                        && cx.model.active.is_some_and(|s| cx.model.turn_running(s)) =>
                {
                    let text = state.input.lines().join("\n").trim().to_owned();
                    return steer(state, cx, text);
                }
                KeyCode::Enter
                    if key
                        .modifiers
                        .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
                {
                    state.input.insert_newline();
                }
                KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => {
                    state.input.insert_newline();
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    return submit_current_input(state, cx);
                }
                KeyCode::Enter => {}
                KeyCode::Up if key.modifiers == KeyModifiers::ALT => {
                    return vec![Action::Command(Command::new("composer.popQueued"))];
                }
                KeyCode::Up if key.modifiers.is_empty() && state.input.cursor().0 == 0 => {
                    history(state, cx, true);
                }
                KeyCode::Down
                    if key.modifiers.is_empty()
                        && state.input.cursor().0 + 1 == state.input.lines().len() =>
                {
                    history(state, cx, false);
                }
                KeyCode::Char('u') if key.modifiers == KeyModifiers::CONTROL => {
                    state.input.delete_line_by_head();
                }
                KeyCode::Char('_') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    state.input.undo();
                }
                KeyCode::Backspace if state.input.is_empty() => {
                    state.attachments.pop();
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) && !c.is_control() =>
                {
                    if c == '?' && is_empty(state) {
                        return vec![Action::Command(Command::new("help.open"))];
                    }
                    if c == '/' && is_empty(state) {
                        state.slash = Some(0);
                    }
                    let cursor = state.input.cursor();
                    let mention = c == '@'
                        && state.slash.is_none()
                        && cursor.1.checked_sub(1).is_none_or(|prev| {
                            state.input.lines()[cursor.0]
                                .chars()
                                .nth(prev)
                                .is_some_and(char::is_whitespace)
                        });
                    state.input.insert_char(c);
                    if mention {
                        return vec![Action::Command(Command::new("composer.mention"))];
                    }
                }
                _ => {
                    state.input.input(key);
                }
            }
            if state.slash.is_some() {
                state.slash = slash_query(state).map(|_| 0);
            }
        }
    }
    Vec::new()
}

fn submit_current_input(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    let input = state.input.lines().join("\n");
    let text = input.trim();
    if state.attachments.is_empty()
        && let Some(command) = text.strip_prefix('!')
    {
        let command = command.trim().to_owned();
        reset_input(state);
        if command.is_empty() {
            return Vec::new();
        }
        let Some(session) = cx.model.active_session() else {
            return vec![Action::Notify(Notice {
                level: NoticeLevel::Info,
                text: "Open a session before running a shell command.".into(),
            })];
        };
        return vec![Action::Effect(Effect::RunShellCommand {
            session: session.id,
            cwd: session.cwd.clone(),
            command,
        })];
    }
    if state.attachments.is_empty()
        && let Some(rest) = text.strip_prefix('/')
    {
        let (name, arg) = match rest.split_once(char::is_whitespace) {
            Some((name, arg)) => (name, Some(arg.trim()).filter(|s| !s.is_empty())),
            None => (rest, None),
        };
        if let Some(mut entry) = slash_entries(name, cx.model, cx.commands)
            .into_iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
        {
            if let Some(arg) = arg {
                if entry.command.id == "composer.slash" {
                    entry.command.arg = Some(format!("{} {arg}", entry.name));
                } else {
                    entry.command.arg = Some(arg.to_owned());
                }
            }
            return run_slash(state, entry);
        }
    }
    send(state, cx, text.to_owned())
}

fn handle_vim_normal(state: &mut State, key: KeyEvent, cx: &UpdateCx) -> Vec<Action> {
    if let Some(pending) = state.vim_pending.take() {
        match (pending, key.code) {
            ('d', KeyCode::Char('d')) => {
                state.input.move_cursor(CursorMove::Head);
                state.input.delete_line_by_end();
                state.input.delete_next_char();
            }
            ('c', KeyCode::Char('c')) => {
                state.input.move_cursor(CursorMove::Head);
                state.input.delete_line_by_end();
                state.vim_mode = VimMode::Insert;
            }
            ('g', KeyCode::Char('g')) => {
                state.input.move_cursor(CursorMove::Top);
            }
            _ => {}
        }
        return Vec::new();
    }
    match key.code {
        KeyCode::Char('i') => state.vim_mode = VimMode::Insert,
        KeyCode::Char('I') => {
            state.input.move_cursor(CursorMove::Head);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('a') => {
            state.input.move_cursor(CursorMove::Forward);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('A') => {
            state.input.move_cursor(CursorMove::End);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('o') => {
            state.input.move_cursor(CursorMove::End);
            state.input.insert_newline();
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('O') => {
            state.input.move_cursor(CursorMove::Head);
            state.input.insert_newline();
            state.input.move_cursor(CursorMove::Up);
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('h') | KeyCode::Left => state.input.move_cursor(CursorMove::Back),
        KeyCode::Char('l') | KeyCode::Right => state.input.move_cursor(CursorMove::Forward),
        KeyCode::Char('j') | KeyCode::Down => state.input.move_cursor(CursorMove::Down),
        KeyCode::Char('k') | KeyCode::Up => state.input.move_cursor(CursorMove::Up),
        KeyCode::Char('w') => state.input.move_cursor(CursorMove::WordForward),
        KeyCode::Char('b') => state.input.move_cursor(CursorMove::WordBack),
        KeyCode::Char('e') => state.input.move_cursor(CursorMove::WordEnd),
        KeyCode::Char('0') | KeyCode::Char('^') => state.input.move_cursor(CursorMove::Head),
        KeyCode::Char('$') => state.input.move_cursor(CursorMove::End),
        KeyCode::Char('G') => state.input.move_cursor(CursorMove::Bottom),
        KeyCode::Char('x') => {
            state.input.delete_next_char();
        }
        KeyCode::Char('D') => {
            state.input.delete_line_by_end();
        }
        KeyCode::Char('C') => {
            state.input.delete_line_by_end();
            state.vim_mode = VimMode::Insert;
        }
        KeyCode::Char('u') => {
            state.input.undo();
        }
        KeyCode::Char('p') => {
            return vec![Action::Effect(Effect::ReadClipboard)];
        }
        KeyCode::Char(c @ ('d' | 'c' | 'g')) => {
            state.vim_pending = Some(c);
        }
        KeyCode::Char('?') if is_empty(state) => {
            return vec![Action::Command(Command::new("help.open"))];
        }
        KeyCode::Char('/') if is_empty(state) => {
            state.vim_mode = VimMode::Insert;
            state.input.insert_char('/');
            state.slash = Some(0);
        }
        KeyCode::Enter if key.modifiers.is_empty() => {
            return submit_current_input(state, cx);
        }
        KeyCode::Esc if is_empty(state) => {
            let now = cx.model.now;
            if let Some(prev) = state.last_esc
                && now - prev <= Duration::milliseconds(600)
            {
                state.last_esc = None;
                return vec![Action::Command(Command::new("session.rewind"))];
            }
            state.last_esc = Some(now);
        }
        _ => {}
    }
    Vec::new()
}

fn placeholder(model: &Model, width: u16) -> String {
    let Some(session) = model.active_session() else {
        return "Pick a chat on the left, or press Ctrl+N".into();
    };
    let name = model
        .account(session.account)
        .map_or_else(|| "the agent".into(), |account| account.display_name());
    let full = if model.hands_off(session.id) {
        format!("Ask {name} anything  ·  Enter opens it in its CLI")
    } else {
        format!("Ask {name} anything")
    };
    if full.width() <= usize::from(width) {
        full
    } else {
        format!("Ask {name}")
    }
}

pub fn view(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let focused = cx.focus == Focus::Composer;
    let shell_mode = is_shell_input(state);
    let borders = if area.height >= 3 {
        Borders::ALL
    } else {
        Borders::TOP
    };
    let border_role = if shell_mode {
        Role::Warning
    } else if focused {
        Role::BorderFocus
    } else {
        Role::Border
    };
    let block = Block::new()
        .borders(borders)
        .border_type(BorderType::Rounded)
        .border_style(cx.theme.fg(border_role))
        .style(cx.theme.pair(Role::Text, Role::ComposerBg));
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.is_empty() {
        return;
    }
    buf.set_stringn(
        inner.x,
        inner.y,
        if shell_mode { "!" } else { "›" },
        1,
        cx.theme.fg(if shell_mode {
            Role::Warning
        } else if focused {
            Role::Accent
        } else {
            Role::TextMuted
        }),
    );
    if inner.width <= 2 {
        return;
    }
    let mut editor = Rect::new(inner.x + 2, inner.y, inner.width - 2, inner.height);
    if !state.attachments.is_empty() && editor.height > 1 {
        editor.height -= 1;
        let count = state.attachments.len();
        buf.set_stringn(
            editor.x,
            editor.bottom(),
            format!("[{count} attached]"),
            usize::from(editor.width),
            cx.theme.fg(Role::TextMuted),
        );
    }
    let mut input = state.input.clone();
    input.set_wrap_mode(WrapMode::Glyph);
    input.set_style(cx.theme.pair(Role::Text, Role::ComposerBg));
    input.set_cursor_style(if focused {
        cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
    } else {
        input.style()
    });
    input.set_cursor_line_style(input.style());
    input.set_selection_style(cx.theme.pair(Role::SelectionFg, Role::SelectionBg));
    if state.attachments.is_empty() {
        input.set_placeholder_text(placeholder(cx.model, editor.width));
        input.set_placeholder_style(cx.theme.fg(Role::ComposerPlaceholder));
    }
    (&input).render(editor, buf);
}

pub fn view_footer(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let theme = cx.theme;
    buf.set_style(area, theme.pair(Role::FooterText, Role::ComposerBg));
    let chips = chips(cx.model, cx.layout.footer_labels, area);
    let left_end = chips
        .first()
        .map_or(area.right(), |chip| chip.x)
        .saturating_sub(1);
    let pill = if cx.focus == Focus::Composer && state.vim_enabled {
        match state.vim_mode {
            VimMode::Normal => " NORMAL ".to_owned(),
            VimMode::Insert => " INSERT ".to_owned(),
        }
    } else if cx.focus == Focus::Composer && is_shell_input(state) {
        " SHELL! ".to_owned()
    } else {
        format!(" {} ", pane_name(cx.focus))
    };
    let (pill_end, _) = buf.set_stringn(
        area.x,
        area.y,
        &pill,
        usize::from(left_end.saturating_sub(area.x)),
        theme
            .pair(Role::TextInverse, Role::Accent)
            .add_modifier(Modifier::BOLD),
    );
    let status = footer_status(state, cx.model);
    let mut x = pill_end + 1;
    if !status.is_empty() {
        buf.set_stringn(
            x,
            area.y,
            &status,
            usize::from(left_end.saturating_sub(x)),
            theme.fg(Role::Accent),
        );
    } else {
        for (index, hint) in hints(cx.focus).iter().enumerate() {
            let text = if index == 0 {
                (*hint).to_owned()
            } else {
                format!("  ·  {hint}")
            };
            let width = u16::try_from(text.width()).unwrap_or(u16::MAX);
            if x.saturating_add(width) > left_end {
                break;
            }
            buf.set_stringn(
                x,
                area.y,
                &text,
                usize::from(width),
                theme.fg(Role::TextFaint),
            );
            x += width;
        }
    }
    for chip in chips {
        buf.set_stringn(
            chip.x,
            area.y,
            format!(" {} ", chip.label),
            usize::from(chip.width),
            theme.fg(Role::FooterText),
        );
    }
}

fn pane_name(focus: Focus) -> &'static str {
    match focus {
        Focus::Composer => "PROMPT",
        Focus::Sidebar => "CHATS",
        Focus::Transcript => "HISTORY",
        Focus::Terminal => "SHELL",
    }
}

fn hints(focus: Focus) -> &'static [&'static str] {
    match focus {
        Focus::Composer => &[
            "Enter send",
            "/ commands",
            "? shortcuts",
            "F6 next pane",
            "Shift+Enter line break",
        ],
        Focus::Sidebar => &[
            "Up/Down move",
            "Enter open",
            "Left/Right fold",
            "Esc back to prompt",
            "? shortcuts",
        ],
        Focus::Transcript => &[
            "Up/Down scroll",
            "Tab next step",
            "Enter expand",
            "Esc back to prompt",
            "? shortcuts",
        ],
        Focus::Terminal => &["F6 leave the shell", "Ctrl+T hide the shell"],
    }
}

fn footer_status(state: &State, model: &Model) -> String {
    let Some(session) = model.active else {
        return String::new();
    };
    let status = match model.status_of(session) {
        SessionStatus::Running => "Running",
        SessionStatus::WaitingPermission => "Permission needed",
        _ => "",
    };
    match (status, queued(state, session)) {
        (_, 0) => status.to_owned(),
        ("", count) => format!("{count} queued"),
        (status, count) => format!("{count} queued · {status}"),
    }
}

struct Chip {
    command: &'static str,
    label: String,
    x: u16,
    width: u16,
}

fn chips(model: &Model, labels: FooterLabels, area: Rect) -> Vec<Chip> {
    let Some(session) = model.active_session() else {
        return Vec::new();
    };
    let caps = model.capabilities.get(&session.account);
    let has = |pick: fn(&hl_core::Capabilities) -> bool| caps.is_some_and(pick);
    let config = model.configs.get(&session.id);
    let value = |pick: fn(&hl_core::SessionConfig) -> Option<&String>, fallback: &str| {
        config
            .and_then(pick)
            .cloned()
            .unwrap_or_else(|| fallback.to_owned())
    };
    let ctx_label = model
        .token_usage
        .get(&session.id)
        .and_then(hl_core::TokenUsage::context_pct)
        .map(|pct| format!("ctx {pct:.0}%"));
    let fast_label = config
        .is_some_and(|cfg| cfg.fast)
        .then(|| "⚡fast".to_owned());
    let entries = [
        (ctx_label, "inspector.context"),
        (fast_label, "composer.fast"),
        (
            model
                .account(session.account)
                .map(|account| account.display_name()),
            "composer.account",
        ),
        (
            (labels.model && has(|caps| !caps.models.is_empty()))
                .then(|| value(|cfg| cfg.model.as_ref(), "Model")),
            "composer.model",
        ),
        (
            (labels.reasoning && has(|caps| !caps.efforts.is_empty()))
                .then(|| value(|cfg| cfg.effort.as_ref(), "Reasoning")),
            "composer.effort",
        ),
        (
            (labels.mode && has(|caps| !caps.modes.is_empty()))
                .then(|| value(|cfg| cfg.mode.as_ref(), "Mode")),
            "composer.mode",
        ),
        (
            has(|caps| !caps.permission_modes.is_empty())
                .then(|| value(|cfg| cfg.permission.as_ref(), "Permission")),
            "composer.permission",
        ),
    ];
    let mut present: Vec<(String, &'static str, u16)> = entries
        .into_iter()
        .filter_map(|(label, command)| {
            let label = label?;
            let width = u16::try_from(label.width() + 2).unwrap_or(u16::MAX);
            Some((label, command, width))
        })
        .collect();
    let room = area.width - area.width / 3;
    for dropped in [
        "inspector.context",
        "composer.fast",
        "composer.effort",
        "composer.model",
        "composer.mode",
        "composer.permission",
        "composer.account",
    ] {
        if present.iter().map(|(_, _, width)| *width).sum::<u16>() <= room {
            break;
        }
        present.retain(|(_, command, _)| *command != dropped);
    }
    let mut x = area.right() - present.iter().map(|(_, _, width)| *width).sum::<u16>();
    present
        .into_iter()
        .map(|(label, command, width)| {
            let chip = Chip {
                command,
                label,
                x,
                width,
            };
            x += width;
            chip
        })
        .collect()
}

struct SlashEntry {
    name: String,
    title: String,
    command: Command,
}

const SLASH_ALIASES: &[(&str, &str)] = &[
    ("new", "session.new"),
    ("clear", "session.clear"),
    ("resume", "session.resume"),
    ("fork", "session.fork"),
    ("rewind", "session.rewind"),
    ("undo", "session.rewind"),
    ("compact", "session.compact"),
    ("review", "session.review"),
    ("init", "session.init"),
    ("rename", "session.rename"),
    ("export", "session.export"),
    ("copy", "transcript.copyLast"),
    ("diff", "review.open"),
    ("branch", "git.branch"),
    ("commit", "git.commit"),
    ("push", "git.push"),
    ("pr", "git.pr"),
    ("worktree", "session.newWorktree"),
    ("model", "composer.model"),
    ("effort", "composer.effort"),
    ("mode", "composer.mode"),
    ("plan", "composer.plan"),
    ("fast", "composer.fast"),
    ("vim", "composer.vim"),
    ("steer", "composer.steer"),
    ("permissions", "composer.permission"),
    ("context", "inspector.context"),
    ("cost", "inspector.context"),
    ("mcp", "inspector.mcp"),
    ("tasks", "inspector.tasks"),
    ("agents", "inspector.tasks"),
    ("skills", "inspector.skills"),
    ("memory", "inspector.memory"),
    ("hooks", "inspector.hooks"),
    ("plugins", "inspector.plugins"),
    ("doctor", "inspector.doctor"),
    ("scripts", "inspector.scripts"),
    ("add-dir", "project.add"),
    ("status", "usage.open"),
    ("usage", "usage.open"),
    ("theme", "settings.open"),
    ("keybindings", "settings.open"),
    ("config", "settings.open"),
    ("settings", "settings.open"),
    ("accounts", "accounts.open"),
    ("terminal", "terminal.toggle"),
    ("sessions", "sidebar.toggle"),
    ("help", "help.open"),
    ("search", "palette.open"),
    ("cli", "session.openInCli"),
    ("exit", "app.quit"),
    ("quit", "app.quit"),
];

fn slash_query(state: &State) -> Option<&str> {
    let [line] = state.input.lines() else {
        return None;
    };
    line.strip_prefix('/')
        .filter(|query| !query.contains(char::is_whitespace))
}

fn slash_entries(query: &str, model: &Model, registry: &Registry) -> Vec<SlashEntry> {
    let query = query.to_lowercase();
    let aliases = SLASH_ALIASES.iter().filter_map(|&(name, id)| {
        let spec = registry.get(id)?;
        let command = match name {
            "theme" => Command::with_arg(id, "theme"),
            "keybindings" => Command::with_arg(id, "keybindings"),
            _ => Command::new(id),
        };
        Some(SlashEntry {
            name: name.to_owned(),
            title: spec.title.clone(),
            command,
        })
    });
    let native = model
        .active_session()
        .and_then(|session| model.capabilities.get(&session.account))
        .into_iter()
        .flat_map(|caps| &caps.slash_commands)
        .filter(|slash| {
            !SLASH_ALIASES
                .iter()
                .any(|(name, _)| slash.name.eq_ignore_ascii_case(name))
        })
        .map(|slash| SlashEntry {
            name: slash.name.clone(),
            title: slash.description.clone(),
            command: Command::with_arg("composer.slash", &slash.name),
        });
    let builtin = registry
        .specs()
        .iter()
        .filter(|spec| {
            spec.listed
                && !matches!(
                    spec.id.as_str(),
                    "composer.slash" | "session.select" | "project.select"
                )
        })
        .map(|spec| SlashEntry {
            name: spec.id.clone(),
            title: spec.title.clone(),
            command: Command::new(&spec.id),
        });
    let mut entries: Vec<_> = aliases
        .chain(native)
        .chain(builtin)
        .filter(|entry| entry.name.to_lowercase().contains(&query))
        .collect();
    entries.sort_by_key(|entry| {
        let name = entry.name.to_lowercase();
        (name != query, !name.starts_with(&query))
    });
    entries
}

fn choose_slash(state: &mut State, entries: Vec<SlashEntry>, index: usize) -> Vec<Action> {
    let index = index.min(entries.len().saturating_sub(1));
    let Some(entry) = entries.into_iter().nth(index) else {
        return Vec::new();
    };
    run_slash(state, entry)
}

fn run_slash(state: &mut State, entry: SlashEntry) -> Vec<Action> {
    reset_input(state);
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
    let entries = slash_entries(slash_query(state).unwrap_or(""), cx.model, cx.commands);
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
        press(&mut state, "alt+4");
        let footer = render(&state).lines().last().unwrap().to_owned();
        let model = footer.find("codex-large").unwrap();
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
        press(&mut state, "alt+4");
        type_text(&mut state, "/sidebar.tog");
        assert!(render(&state).contains("/sidebar.toggle"));
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).starts_with(" Chats"));
        type_text(&mut state, "/compact focus on auth");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::CompactSession {
                session: state.model.active.unwrap(),
                instructions: Some("focus on auth".into()),
            })]
        );
        type_text(&mut state, "/insights");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::Prompt {
                session: state.model.active.unwrap(),
                text: "/insights".into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn a_file_mention_and_clipboard_image_stay_with_the_queued_message() {
        let mut state = booted(100, 30);
        press(&mut state, "alt+4");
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

    #[test]
    fn inline_shell_vim_mode_fast_mode_steering_and_double_esc_rewind_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+4");
        let session = state.model.active_session().unwrap().clone();

        type_text(&mut state, "!git status");
        assert!(render(&state).contains("SHELL!"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::RunShellCommand {
                session: session.id,
                cwd: session.cwd.clone(),
                command: "git status".into(),
            }]
        );

        let effects = press(&mut state, "alt+f");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::SetSessionConfig {
                session: session.id,
                setting: SessionSetting::Fast(true),
            })]
        );

        type_text(&mut state, "/vim");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("NORMAL"));
        type_text(&mut state, "ihello");
        assert!(render(&state).contains("INSERT"));
        press(&mut state, "esc");
        assert!(render(&state).contains("NORMAL"));
        type_text(&mut state, "0x");
        let effects = press(&mut state, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::Prompt {
                session: session.id,
                text: "ello".into(),
                attachments: Vec::new(),
            })]
        );

        type_text(&mut state, "inudge it");
        press(&mut state, "esc");
        let effects = press(&mut state, "alt+enter");
        assert!(effects.is_empty());
        type_text(&mut state, "i");
        let effects = press(&mut state, "alt+enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(EngineCommand::SteerTurn {
                session: session.id,
                text: "nudge it".into(),
                attachments: Vec::new(),
            })]
        );

        type_text(&mut state, "queued item");
        assert!(press(&mut state, "enter").is_empty());
        assert_eq!(super::queued(&state.composer, session.id), 1);
        press(&mut state, "alt+up");
        assert_eq!(super::queued(&state.composer, session.id), 0);
        assert!(render(&state).contains("queued item"));
    }

    #[test]
    fn reverse_history_search_and_external_editor_and_double_esc_work() {
        let mut state = booted(120, 30);
        press(&mut state, "alt+4");
        press(&mut state, "ctrl+r");
        assert!(render(&state).contains("Reverse search prompt history"));
        press(&mut state, "enter");
        assert!(render(&state).contains("split the db module"));
        assert_eq!(
            press(&mut state, "ctrl+g"),
            vec![Effect::EditInExternalEditor {
                initial: "split the db module into a reader and a writer".into(),
            }]
        );
        update(
            &mut state,
            Action::Composer(Msg::ExternalEdited("edited prompt".into())),
        );
        assert!(render(&state).contains("edited prompt"));
        press(&mut state, "ctrl+c");
        press(&mut state, "esc");
        press(&mut state, "esc");
        assert!(render(&state).contains("Rewind to checkpoint"));
    }
}

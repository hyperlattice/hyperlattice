use crate::app::{Action, UpdateCx, ViewCx};
use crate::theme::Role;
use crate::ui;
use hl_core::{ProjectId, SessionId};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent};
use ratatui::layout::Rect;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub title: String,
    pub kind: Kind,
    pub purpose: Purpose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    List(Vec<Item>),
    Input { initial: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub value: String,
    pub label: String,
    pub detail: String,
}

impl Item {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            detail: String::new(),
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Purpose {
    NewSession {
        project: ProjectId,
    },
    RenameSession(SessionId),
    DeleteSession(SessionId),
    AddProject,
    RemoveProject(ProjectId),
    SessionSetting {
        session: SessionId,
        kind: SettingKind,
    },
    Module {
        owner: &'static str,
        tag: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingKind {
    Model,
    Effort,
    Mode,
    Permission,
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: Option<Open>,
}

#[derive(Clone, Debug)]
struct Open {
    spec: Spec,
    selected: usize,
    input: String,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Open(Spec),
    Close,
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

pub fn update(state: &mut State, msg: Msg, _cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Open(spec) => {
            let input = match &spec.kind {
                Kind::Input { initial } => initial.clone(),
                Kind::List(_) => String::new(),
            };
            state.open = Some(Open {
                spec,
                selected: 0,
                input,
            });
        }
        Msg::Close => state.open = None,
        Msg::Paste(text) => {
            if let Some(open) = &mut state.open
                && matches!(open.spec.kind, Kind::Input { .. })
            {
                open.input.extend(text.chars().filter(|c| !c.is_control()));
            }
        }
        Msg::Mouse(_) => {}
        Msg::Key(key) => {
            let Some(open) = &mut state.open else {
                return Vec::new();
            };
            match (&open.spec.kind, key.code) {
                (_, KeyCode::Esc) => state.open = None,
                (Kind::List(items), KeyCode::Down) => {
                    open.selected = (open.selected + 1).min(items.len().saturating_sub(1));
                }
                (Kind::List(_), KeyCode::Up) => open.selected = open.selected.saturating_sub(1),
                (Kind::List(items), KeyCode::Enter) => {
                    let value = items.get(open.selected).map(|item| item.value.clone());
                    let purpose = open.spec.purpose.clone();
                    state.open = None;
                    return value
                        .map(|value| Action::Picked { purpose, value })
                        .into_iter()
                        .collect();
                }
                (Kind::Input { .. }, KeyCode::Enter) => {
                    let picked = Action::Picked {
                        purpose: open.spec.purpose.clone(),
                        value: open.input.trim().to_owned(),
                    };
                    state.open = None;
                    return vec![picked];
                }
                (Kind::Input { .. }, KeyCode::Backspace) => {
                    open.input.pop();
                }
                (Kind::Input { .. }, KeyCode::Char(c))
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    open.input.push(c);
                }
                _ => {}
            }
        }
    }
    Vec::new()
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(open) = &state.open else {
        return;
    };
    let rows = match &open.spec.kind {
        Kind::List(items) => items.len(),
        Kind::Input { .. } => 1,
    };
    let height = u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(2);
    let Some(inner) = ui::panel(
        ui::centered(area, 64, height),
        buf,
        &open.spec.title,
        cx.theme,
    ) else {
        return;
    };
    match &open.spec.kind {
        Kind::Input { .. } => {
            buf.set_stringn(
                inner.x,
                inner.y,
                format!("{}_", open.input),
                inner.width as usize,
                cx.theme.fg(Role::Text),
            );
        }
        Kind::List(items) => {
            for (row, item) in (inner.y..inner.bottom()).zip(items) {
                let selected = usize::from(row - inner.y) == open.selected;
                let style = if selected {
                    cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                } else {
                    cx.theme.fg(Role::Text)
                };
                buf.set_style(Rect::new(inner.x, row, inner.width, 1), style);
                let (x, _) = buf.set_stringn(
                    inner.x,
                    row,
                    format!(" {}", item.label),
                    inner.width as usize,
                    style,
                );
                let left = inner.right().saturating_sub(x) as usize;
                buf.set_stringn(
                    x,
                    row,
                    format!("  {}", item.detail),
                    left,
                    style.fg(cx.theme.color(Role::TextMuted)),
                );
            }
        }
    }
}

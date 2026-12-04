use crate::app::{Action, UpdateCx, ViewCx};
use crate::theme::Role;
use crate::ui;
use hl_core::{AccountId, LoginMethod, ProjectId, ProviderId, SessionId};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub title: String,
    pub kind: Kind,
    pub purpose: Purpose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    List(Vec<Item>),
    Search { items: Vec<Item>, initial: String },
    Input { initial: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub value: String,
    pub label: String,
    pub detail: String,
    lower_label: String,
}

impl Item {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            value: value.into(),
            lower_label: label.to_lowercase(),
            label,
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
    SwitchAccount,
    NewWorktreeAccount {
        project: ProjectId,
    },
    NewWorktreeBranch {
        account: AccountId,
        project: ProjectId,
    },
    ResumeSession,
    UnarchiveSession,
    RenameSession(SessionId),
    DeleteSession(SessionId),
    FinishWorktree(SessionId),
    RewindTurn {
        session: SessionId,
    },
    RewindScope {
        session: SessionId,
        turn: usize,
    },
    ReviewTarget {
        session: SessionId,
    },
    ReviewInput {
        session: SessionId,
        kind: ReviewInputKind,
    },
    ExportPath {
        session: SessionId,
    },
    ImportPath,
    ChangeDir {
        session: SessionId,
    },
    SetGoal {
        session: SessionId,
    },
    CopyChoice,
    RebindKey {
        command: String,
        arg: Option<String>,
        when: Option<String>,
    },
    GitBranch {
        session: SessionId,
        cwd: std::path::PathBuf,
    },
    GitNewBranch {
        session: SessionId,
        cwd: std::path::PathBuf,
    },
    GitCommit {
        cwd: std::path::PathBuf,
    },
    GitPrTitle {
        cwd: std::path::PathBuf,
    },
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
    SignIn(AccountId),
    SignInValue {
        account: AccountId,
        method: LoginMethod,
    },
    AddAccountProvider,
    AddAccountLabel {
        provider: ProviderId,
    },
    AddAccountMethod {
        provider: ProviderId,
        label: String,
    },
    AddAccountValue {
        provider: ProviderId,
        label: String,
        method: LoginMethod,
    },
    RemoveAccount(AccountId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReviewInputKind {
    BaseBranch,
    Commit,
    Custom,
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
    filtered: Vec<usize>,
    filtered_query: Option<String>,
}

fn source_items(kind: &Kind) -> &[Item] {
    match kind {
        Kind::List(items) | Kind::Search { items, .. } => items,
        Kind::Input { .. } => &[],
    }
}

impl Open {
    fn new(spec: Spec) -> Self {
        let input = match &spec.kind {
            Kind::Input { initial } | Kind::Search { initial, .. } => initial.clone(),
            Kind::List(_) => String::new(),
        };
        let mut open = Self {
            spec,
            selected: 0,
            input,
            filtered: Vec::new(),
            filtered_query: None,
        };
        open.refilter();
        open
    }

    fn source_items(&self) -> &[Item] {
        source_items(&self.spec.kind)
    }

    /// Matches are `lower_label.contains(query)` on the lowercased query, so
    /// when the new lowercased query contains the previous one, every match is
    /// already among the previous matches. The check is done on lowercased
    /// text, not raw input, because Unicode case mapping is context-sensitive
    /// (an appended letter can turn a final `ς` into `σ`).
    fn refilter(&mut self) {
        let query = self.input.to_lowercase();
        if self.filtered_query.as_deref() == Some(query.as_str()) {
            return;
        }
        let items = source_items(&self.spec.kind);
        if query.is_empty() {
            self.filtered.clear();
            self.filtered.extend(0..items.len());
        } else if self
            .filtered_query
            .as_deref()
            .is_some_and(|previous| query.contains(previous))
        {
            self.filtered
                .retain(|&index| items[index].lower_label.contains(&query));
        } else {
            self.filtered.clear();
            self.filtered.extend(
                items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| item.lower_label.contains(&query))
                    .map(|(index, _)| index),
            );
        }
        self.filtered_query = Some(query);
    }

    fn len(&self) -> usize {
        self.filtered.len()
    }

    fn item(&self, index: usize) -> Option<&Item> {
        self.filtered
            .get(index)
            .and_then(|source| self.source_items().get(*source))
    }

    fn edit_input(&mut self, edit: impl FnOnce(&mut String)) {
        edit(&mut self.input);
        self.selected = 0;
        self.refilter();
    }

    fn input_row(&self) -> bool {
        matches!(self.spec.kind, Kind::Input { .. } | Kind::Search { .. })
    }

    fn list_area(&self, inner: Rect) -> Rect {
        let top = u16::from(self.input_row()).min(inner.height);
        Rect::new(inner.x, inner.y + top, inner.width, inner.height - top)
    }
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

fn bounds(open: &Open, area: Rect) -> Rect {
    let rows = match &open.spec.kind {
        Kind::List(items) => items.len().max(1),
        Kind::Search { items, .. } => items.len().max(1).saturating_add(1),
        Kind::Input { .. } => 1,
    };
    ui::centered(area, 64, rows.min(16) as u16 + 2)
}

fn first_visible(selected: usize, inner: Rect) -> usize {
    (selected + 1).saturating_sub(usize::from(inner.height))
}

fn pick(state: &mut State) -> Vec<Action> {
    let Some(open) = state.open.as_ref() else {
        return Vec::new();
    };
    let value = match &open.spec.kind {
        Kind::List(_) | Kind::Search { .. } => {
            open.item(open.selected).map(|item| item.value.clone())
        }
        Kind::Input { .. } => Some(open.input.trim().to_owned()),
    };
    let purpose = open.spec.purpose.clone();
    if let Some(value) = value {
        state.open = None;
        return vec![Action::Picked { purpose, value }];
    }
    Vec::new()
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Open(spec) => {
            state.open = Some(Open::new(spec));
        }
        Msg::Close => state.open = None,
        Msg::Paste(text) => {
            if let Some(open) = &mut state.open
                && open.input_row()
            {
                open.edit_input(|input| input.extend(text.chars().filter(|c| !c.is_control())));
            }
        }
        Msg::Mouse(mouse) => {
            let Some(open) = &mut state.open else {
                return Vec::new();
            };
            let panel = bounds(open, cx.layout.area);
            let list = open.list_area(panel.inner(Margin::new(1, 1)));
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && !ui::contains(panel, mouse.column, mouse.row)
            {
                state.open = None;
            } else if ui::contains(list, mouse.column, mouse.row) {
                let count = open.len();
                match mouse.kind {
                    MouseEventKind::Down(MouseButton::Left) => {
                        let index =
                            first_visible(open.selected, list) + usize::from(mouse.row - list.y);
                        if index < count {
                            open.selected = index;
                            return pick(state);
                        }
                    }
                    MouseEventKind::ScrollUp => open.selected = open.selected.saturating_sub(1),
                    MouseEventKind::ScrollDown => {
                        open.selected = (open.selected + 1).min(count.saturating_sub(1));
                    }
                    _ => {}
                }
            }
        }
        Msg::Key(key) => {
            let Some(open) = &mut state.open else {
                return Vec::new();
            };
            match (&open.spec.kind, key.code) {
                (_, KeyCode::Esc) => state.open = None,
                (Kind::List(_) | Kind::Search { .. }, KeyCode::Down) => {
                    open.selected = (open.selected + 1).min(open.len().saturating_sub(1));
                }
                (Kind::List(_) | Kind::Search { .. }, KeyCode::Up) => {
                    open.selected = open.selected.saturating_sub(1)
                }
                (Kind::List(_) | Kind::Search { .. }, KeyCode::PageDown) => {
                    open.selected = (open.selected + 8).min(open.len().saturating_sub(1));
                }
                (Kind::List(_) | Kind::Search { .. }, KeyCode::PageUp) => {
                    open.selected = open.selected.saturating_sub(8);
                }
                (Kind::Search { .. }, KeyCode::Char('r'))
                    if key.modifiers == KeyModifiers::CONTROL =>
                {
                    let count = open.len();
                    if count > 0 {
                        open.selected = (open.selected + 1) % count;
                    }
                }
                (Kind::Search { .. }, KeyCode::Char('s'))
                    if key.modifiers == KeyModifiers::CONTROL =>
                {
                    let count = open.len();
                    if count > 0 {
                        open.selected = (open.selected + count - 1) % count;
                    }
                }
                (Kind::Input { .. } | Kind::Search { .. }, KeyCode::Char('u'))
                    if key.modifiers == KeyModifiers::CONTROL =>
                {
                    open.edit_input(String::clear);
                }
                (_, KeyCode::Enter) => return pick(state),
                (Kind::Input { .. } | Kind::Search { .. }, KeyCode::Backspace) => {
                    open.edit_input(|input| {
                        input.pop();
                    });
                }
                (Kind::Input { .. } | Kind::Search { .. }, KeyCode::Char(c))
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    open.edit_input(|input| input.push(c));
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
    let Some(inner) = ui::panel(bounds(open, area), buf, &open.spec.title, cx.theme) else {
        return;
    };
    if open.input_row() {
        let secret = match open.spec.purpose {
            Purpose::SignInValue { method, .. } | Purpose::AddAccountValue { method, .. } => {
                method.is_secret()
            }
            _ => false,
        };
        let shown = if secret {
            "•".repeat(open.input.chars().count().min(48))
        } else {
            open.input.clone()
        };
        buf.set_stringn(
            inner.x,
            inner.y,
            format!("{shown}_"),
            inner.width as usize,
            cx.theme.fg(Role::Text),
        );
    }
    let list = open.list_area(inner);
    if list.is_empty() {
        return;
    }
    if open.len() == 0 {
        buf.set_stringn(
            list.x,
            list.y,
            "No options",
            list.width as usize,
            cx.theme.fg(Role::TextMuted),
        );
    }
    let first = first_visible(open.selected, list);
    for (row, item) in (list.y..list.bottom()).zip(
        open.filtered
            .iter()
            .skip(first)
            .filter_map(|index| open.source_items().get(*index)),
    ) {
        let selected = first + usize::from(row - list.y) == open.selected;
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

#[cfg(test)]
mod tests {
    use super::{Item, Kind, Purpose, Spec};
    use crate::app::AppState;
    use crate::app::{Action, Effect, update};
    use crate::testing::{empty, press, render, type_text};
    use hl_core::EngineCommand;
    use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    #[test]
    fn a_small_list_keeps_the_chosen_item_visible_and_clickable() {
        let mut state = empty(80, 6);
        let items = (0..20)
            .map(|index| {
                let path = format!("path-{index}");
                Item::new(&path, &path)
            })
            .collect();
        update(
            &mut state,
            Action::OpenPicker(Spec {
                title: "Choose a path".into(),
                kind: Kind::List(items),
                purpose: Purpose::AddProject,
            }),
        );
        for _ in 0..19 {
            press(&mut state, "down");
        }
        assert!(render(&state).contains("path-19"));
        assert_eq!(
            update(
                &mut state,
                Action::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column: 40,
                    row: 4,
                    modifiers: KeyModifiers::NONE,
                })
            ),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "path-19".into()
            })]
        );
    }

    fn open_search(labels: &[&str]) -> AppState {
        let mut state = empty(80, 24);
        let items = labels
            .iter()
            .map(|label| Item::new(*label, *label))
            .collect();
        update(
            &mut state,
            Action::OpenPicker(Spec {
                title: "Choose a path".into(),
                kind: Kind::Search {
                    items,
                    initial: String::new(),
                },
                purpose: Purpose::AddProject,
            }),
        );
        state
    }

    fn shown(state: &AppState, labels: &[&str]) -> Vec<String> {
        let screen = render(state);
        labels
            .iter()
            .filter(|label| {
                screen
                    .lines()
                    .any(|line| line.split_whitespace().any(|word| word == **label))
            })
            .map(|label| (*label).to_owned())
            .collect()
    }

    const LABELS: &[&str] = &["alpha", "alphabet", "Alpine", "beta", "ALPHA-2"];

    #[test]
    fn typing_narrows_and_backspace_and_clear_widen_the_search() {
        let mut state = open_search(LABELS);
        assert_eq!(shown(&state, LABELS), LABELS);
        type_text(&mut state, "al");
        assert_eq!(
            shown(&state, LABELS),
            ["alpha", "alphabet", "Alpine", "ALPHA-2"]
        );
        type_text(&mut state, "ph");
        assert_eq!(shown(&state, LABELS), ["alpha", "alphabet", "ALPHA-2"]);
        type_text(&mut state, "ab");
        assert_eq!(shown(&state, LABELS), ["alphabet"]);
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        assert_eq!(shown(&state, LABELS), ["alpha", "alphabet", "ALPHA-2"]);
        press(&mut state, "backspace");
        assert_eq!(
            shown(&state, LABELS),
            ["alpha", "alphabet", "Alpine", "ALPHA-2"]
        );
        type_text(&mut state, "zz");
        assert!(shown(&state, LABELS).is_empty());
        assert!(render(&state).contains("No options"));
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        assert_eq!(
            shown(&state, LABELS),
            ["alpha", "alphabet", "Alpine", "ALPHA-2"]
        );
        press(&mut state, "ctrl+u");
        assert_eq!(shown(&state, LABELS), LABELS);
        type_text(&mut state, "et");
        assert_eq!(shown(&state, LABELS), ["alphabet", "beta"]);
    }

    #[test]
    fn a_query_that_does_not_extend_the_previous_one_rescans_every_item() {
        let mut state = open_search(LABELS);
        type_text(&mut state, "beta");
        assert_eq!(shown(&state, LABELS), ["beta"]);
        for _ in 0..4 {
            press(&mut state, "backspace");
        }
        update(&mut state, Action::Paste("PHA".into()));
        assert_eq!(shown(&state, LABELS), ["alpha", "alphabet", "ALPHA-2"]);
        update(&mut state, Action::Paste("-".into()));
        assert_eq!(shown(&state, LABELS), ["ALPHA-2"]);
    }

    #[test]
    fn unicode_case_mapping_changes_never_hide_matches() {
        let labels = ["ΟΣΑ", "ΟΔΟΣ", "Straße"];
        let mut state = open_search(&labels);
        // Lowercases to the final-sigma query "ος", which "οσα" does not contain.
        type_text(&mut state, "ΟΣ");
        assert_eq!(shown(&state, &labels), ["ΟΔΟΣ"]);
        // Now lowercases to "οσα": the sigma is no longer final, so earlier
        // non-matches must be reconsidered.
        type_text(&mut state, "Α");
        assert_eq!(shown(&state, &labels), ["ΟΣΑ"]);
        press(&mut state, "backspace");
        assert_eq!(shown(&state, &labels), ["ΟΔΟΣ"]);
        press(&mut state, "ctrl+u");
        type_text(&mut state, "STRASSE");
        assert!(shown(&state, &labels).is_empty());
        press(&mut state, "ctrl+u");
        type_text(&mut state, "STRAß");
        assert_eq!(shown(&state, &labels), ["Straße"]);
    }
}

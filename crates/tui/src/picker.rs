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
    all: Vec<usize>,
    narrowing: Vec<Narrowed>,
    #[cfg(test)]
    label_checks: usize,
}

/// A query and the filtered indices it matched, kept so that extending the
/// query only rescans the previous matches and backspacing restores them.
#[derive(Clone, Debug)]
struct Narrowed {
    query: String,
    filtered: Vec<usize>,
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
            all: Vec::new(),
            narrowing: Vec::new(),
            #[cfg(test)]
            label_checks: 0,
        };
        open.all = (0..open.source_items().len()).collect();
        open.refilter();
        open
    }

    fn filtered(&self) -> &[usize] {
        self.narrowing
            .last()
            .map_or(&self.all, |narrowed| &narrowed.filtered)
    }

    fn source_items(&self) -> &[Item] {
        match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items,
            Kind::Input { .. } => &[],
        }
    }

    fn refilter(&mut self) {
        let query = self.input.to_lowercase();
        if query.is_empty() {
            self.narrowing.clear();
            return;
        }
        // Matches for the new query are a subset of the matches for any
        // lowercased query it extends; comparing lowercased forms keeps this
        // sound when case mapping is context-sensitive (e.g. final sigma).
        while self
            .narrowing
            .last()
            .is_some_and(|narrowed| !query.starts_with(&narrowed.query))
        {
            self.narrowing.pop();
        }
        if self
            .narrowing
            .last()
            .is_some_and(|narrowed| narrowed.query == query)
        {
            return;
        }
        let items = match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items.as_slice(),
            Kind::Input { .. } => &[],
        };
        let matches = |index: &usize| items[*index].lower_label.contains(&query);
        let filtered: Vec<usize> = match self.narrowing.last() {
            Some(narrowed) => narrowed.filtered.iter().copied().filter(matches).collect(),
            None => (0..items.len()).filter(matches).collect(),
        };
        #[cfg(test)]
        {
            self.label_checks += self
                .narrowing
                .last()
                .map_or(items.len(), |narrowed| narrowed.filtered.len());
        }
        self.narrowing.push(Narrowed { query, filtered });
    }

    fn len(&self) -> usize {
        self.filtered().len()
    }

    fn item(&self, index: usize) -> Option<&Item> {
        self.filtered()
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
        open.filtered()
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
    use super::{Item, Kind, Open, Purpose, Spec};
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

    fn search(labels: &[&str]) -> Spec {
        Spec {
            title: "Search".into(),
            kind: Kind::Search {
                items: labels
                    .iter()
                    .map(|label| Item::new(*label, *label))
                    .collect(),
                initial: String::new(),
            },
            purpose: Purpose::AddProject,
        }
    }

    fn labels(open: &Open) -> Vec<&str> {
        (0..open.len())
            .filter_map(|index| open.item(index))
            .map(|item| item.label.as_str())
            .collect()
    }

    fn type_into(open: &mut Open, text: &str) {
        for c in text.chars() {
            open.edit_input(|input| input.push(c));
        }
    }

    fn backspace(open: &mut Open) {
        open.edit_input(|input| {
            input.pop();
        });
    }

    #[test]
    fn narrowing_a_search_only_rescans_previous_matches() {
        let names: Vec<String> = (0..10_000).map(|index| format!("item-{index}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut open = Open::new(search(&names));
        assert_eq!(open.label_checks, 0);

        type_into(&mut open, "item-123");
        assert_eq!(
            labels(&open),
            [
                "item-123",
                "item-1230",
                "item-1231",
                "item-1232",
                "item-1233"
            ]
            .into_iter()
            .chain(["item-1234", "item-1235", "item-1236", "item-1237"])
            .chain(["item-1238", "item-1239"])
            .collect::<Vec<_>>()
        );
        let typed = open.label_checks;
        let rescanning_every_keystroke = 8 * names.len();
        assert_eq!(typed, 6 * names.len() + 1_111 + 111);
        assert!(typed < rescanning_every_keystroke);

        backspace(&mut open);
        backspace(&mut open);
        assert_eq!(
            open.label_checks, typed,
            "backspacing reuses earlier matches"
        );
        assert_eq!(labels(&open).len(), 1_111);
        assert!(labels(&open).iter().all(|label| label.contains("item-1")));

        type_into(&mut open, "9");
        assert_eq!(open.label_checks, typed + 1_111);
        assert_eq!(labels(&open).len(), 111);

        open.edit_input(String::clear);
        assert_eq!(open.label_checks, typed + 1_111);
        assert_eq!(labels(&open).len(), names.len());

        type_into(&mut open, "9999");
        assert_eq!(labels(&open), ["item-9999"]);
    }

    #[test]
    fn widening_or_replacing_a_query_matches_a_fresh_filter() {
        let mut open = Open::new(search(&["Alpha", "alpine", "Beta", "ALPS", "gamma"]));
        type_into(&mut open, "ALP");
        assert_eq!(labels(&open), ["Alpha", "alpine", "ALPS"]);
        type_into(&mut open, "h");
        assert_eq!(labels(&open), ["Alpha"]);
        backspace(&mut open);
        backspace(&mut open);
        assert_eq!(labels(&open), ["Alpha", "alpine", "ALPS"]);
        open.edit_input(|input| *input = "ma".into());
        assert_eq!(labels(&open), ["gamma"]);
        open.edit_input(|input| *input = "a".into());
        assert_eq!(labels(&open), ["Alpha", "alpine", "Beta", "ALPS", "gamma"]);
        open.edit_input(String::clear);
        assert_eq!(labels(&open), ["Alpha", "alpine", "Beta", "ALPS", "gamma"]);
    }

    #[test]
    fn context_sensitive_unicode_case_does_not_drop_matches() {
        let mut open = Open::new(search(&["ΑΣ", "ΑΣΑ", "Straße"]));
        type_into(&mut open, "ΑΣ");
        assert_eq!(labels(&open), ["ΑΣ"]);
        type_into(&mut open, "Α");
        assert_eq!(labels(&open), ["ΑΣΑ"]);
        backspace(&mut open);
        assert_eq!(labels(&open), ["ΑΣ"]);
        open.edit_input(String::clear);
        type_into(&mut open, "STRASSE");
        assert!(labels(&open).is_empty());
        open.edit_input(String::clear);
        type_into(&mut open, "STRAß");
        assert_eq!(labels(&open), ["Straße"]);
    }

    #[test]
    fn search_typing_backspace_and_clear_pick_from_the_visible_matches() {
        let mut state = empty(80, 12);
        update(
            &mut state,
            Action::OpenPicker(search(&["alpha", "beta", "alphabet", "gamma"])),
        );
        type_text(&mut state, "alphab");
        let screen = render(&state);
        assert!(screen.contains("alphabet"));
        assert!(!screen.contains(" alpha  "));
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        let screen = render(&state);
        assert!(screen.contains("alphabet") && screen.contains(" alpha"));
        assert!(!screen.contains("beta"));
        press(&mut state, "ctrl+u");
        assert!(render(&state).contains("gamma"));
        type_text(&mut state, "MM");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "gamma".into()
            })]
        );
    }
}

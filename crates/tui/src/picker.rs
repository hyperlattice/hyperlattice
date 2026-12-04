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
    filter: Filter,
}

#[derive(Clone, Debug, Default)]
struct Filter {
    all: Vec<usize>,
    levels: Vec<(String, Vec<usize>)>,
}

impl Filter {
    fn new(len: usize) -> Self {
        Self {
            all: (0..len).collect(),
            levels: Vec::new(),
        }
    }

    fn matches(&self) -> &[usize] {
        self.levels
            .last()
            .map_or(self.all.as_slice(), |(_, matches)| matches.as_slice())
    }

    fn update(&mut self, items: &[Item], input: &str) -> usize {
        let query = if input.is_ascii() {
            input.to_ascii_lowercase()
        } else {
            input.to_lowercase()
        };
        while self
            .levels
            .last()
            .is_some_and(|(previous, _)| !query.contains(previous.as_str()))
        {
            self.levels.pop();
        }
        if query.is_empty()
            || self
                .levels
                .last()
                .is_some_and(|(previous, _)| *previous == query)
        {
            return 0;
        }
        let candidates = self.matches();
        let matches = candidates
            .iter()
            .copied()
            .filter(|index| {
                items
                    .get(*index)
                    .is_some_and(|item| item.lower_label.contains(&query))
            })
            .collect();
        let scanned = candidates.len();
        self.levels.push((query, matches));
        scanned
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
            filter: Filter::default(),
        };
        open.filter = Filter::new(open.source_items().len());
        open.refilter();
        open
    }

    fn source_items(&self) -> &[Item] {
        match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items,
            Kind::Input { .. } => &[],
        }
    }

    fn refilter(&mut self) {
        let items = match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items.as_slice(),
            Kind::Input { .. } => &[],
        };
        self.filter.update(items, &self.input);
    }

    fn len(&self) -> usize {
        self.filter.matches().len()
    }

    fn item(&self, index: usize) -> Option<&Item> {
        self.filter
            .matches()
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
        open.filter
            .matches()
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
    use super::{Filter, Item, Kind, Purpose, Spec};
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

    fn labels(items: &[Item], filter: &Filter) -> Vec<String> {
        filter
            .matches()
            .iter()
            .map(|index| items[*index].label.clone())
            .collect()
    }

    fn scan(items: &[Item], input: &str) -> Vec<String> {
        let query = input.to_lowercase();
        items
            .iter()
            .filter(|item| item.label.to_lowercase().contains(&query))
            .map(|item| item.label.clone())
            .collect()
    }

    fn large_items() -> Vec<Item> {
        (0..10_000)
            .map(|index| {
                let label = format!(
                    "Session {index:05} {}",
                    ["alpha", "Beta", "gamma"][index % 3]
                );
                Item::new(format!("v{index}"), label)
            })
            .collect()
    }

    #[test]
    fn typing_a_narrowing_query_only_rescans_the_previous_matches() {
        let items = large_items();
        let mut filter = Filter::new(items.len());
        assert_eq!(filter.update(&items, "b"), items.len());
        let after_b = filter.matches().len();
        assert_eq!(filter.update(&items, "be"), after_b);
        let after_be = filter.matches().len();
        assert!(after_be < items.len());
        assert_eq!(filter.update(&items, "BET"), after_be);
        assert_eq!(labels(&items, &filter), scan(&items, "bet"));
        assert_eq!(filter.update(&items, "bet"), 0);
    }

    #[test]
    fn backspacing_and_clearing_restore_the_wider_matches_without_rescanning() {
        let items = large_items();
        let mut filter = Filter::new(items.len());
        for input in ["0", "00", "001", "0012"] {
            filter.update(&items, input);
        }
        assert_eq!(labels(&items, &filter), scan(&items, "0012"));
        for input in ["001", "00", "0"] {
            assert_eq!(filter.update(&items, input), 0);
            assert_eq!(labels(&items, &filter), scan(&items, input));
        }
        assert_eq!(filter.update(&items, ""), 0);
        assert_eq!(filter.matches().len(), items.len());
        assert_eq!(filter.update(&items, "gamma"), items.len());
        assert_eq!(labels(&items, &filter), scan(&items, "gamma"));
    }

    #[test]
    fn a_query_that_does_not_extend_the_last_one_rescans_its_closest_base() {
        let items = large_items();
        let mut filter = Filter::new(items.len());
        filter.update(&items, "al");
        let after_al = filter.matches().len();
        filter.update(&items, "alp");
        assert_eq!(filter.update(&items, "alx"), after_al);
        assert!(filter.matches().is_empty());
        assert_eq!(filter.update(&items, "be"), items.len());
        assert_eq!(labels(&items, &filter), scan(&items, "be"));
    }

    #[test]
    fn unicode_queries_keep_full_case_folding() {
        let items: Vec<Item> = ["ΟΔΟΣ", "ΟΔΟΣΑ", "İstanbul", "ÉCOLE", "straße", "plain"]
            .into_iter()
            .map(|label| Item::new(label, label))
            .collect();
        let mut filter = Filter::new(items.len());
        let mut input = String::new();
        for c in "ΟΔΟΣΑ".chars() {
            input.push(c);
            filter.update(&items, &input);
            assert_eq!(labels(&items, &filter), scan(&items, &input), "{input}");
        }
        while input.pop().is_some() {
            filter.update(&items, &input);
            assert_eq!(labels(&items, &filter), scan(&items, &input), "{input}");
        }
        for query in ["i̇st", "İST", "école", "É", "STRASSE", "STRAẞE", "Straße"] {
            filter.update(&items, query);
            assert_eq!(labels(&items, &filter), scan(&items, query), "{query}");
        }
    }

    #[test]
    fn a_large_search_picker_narrows_widens_and_clears_as_you_type() {
        let mut state = empty(80, 12);
        update(
            &mut state,
            Action::OpenPicker(Spec {
                title: "Find a path".into(),
                kind: Kind::Search {
                    items: (0..5_000)
                        .map(|index| {
                            let path = format!("path-{index}");
                            Item::new(&path, &path)
                        })
                        .collect(),
                    initial: String::new(),
                },
                purpose: Purpose::AddProject,
            }),
        );
        type_text(&mut state, "PATH-4999");
        let screen = render(&state);
        assert!(screen.contains("path-4999"));
        assert!(!screen.contains("path-4998"));
        type_text(&mut state, "x");
        assert!(render(&state).contains("No options"));
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        let screen = render(&state);
        assert!(screen.contains("path-499 "));
        assert!(screen.contains("path-4990"));
        press(&mut state, "ctrl+u");
        assert!(render(&state).contains("path-0 "));
        type_text(&mut state, "h-1234");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "path-1234".into()
            })]
        );
    }
}

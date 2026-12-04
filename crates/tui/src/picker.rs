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
    filter: Narrowing,
}

/// Matches for a chain of queries where each query contains the previous one,
/// so a narrowing keystroke only rescans the previous matches.
#[derive(Clone, Debug, Default)]
struct Narrowing {
    levels: Vec<Level>,
}

#[derive(Clone, Debug)]
struct Level {
    query: String,
    matches: Vec<usize>,
}

impl Narrowing {
    fn matches(&self) -> &[usize] {
        self.levels.last().map_or(&[], |level| &level.matches)
    }

    fn update(&mut self, query: String, len: usize, mut hit: impl FnMut(usize, &str) -> bool) {
        while self
            .levels
            .last()
            .is_some_and(|level| !query.contains(level.query.as_str()))
        {
            self.levels.pop();
        }
        if self.levels.last().is_some_and(|level| level.query == query) {
            return;
        }
        let matches = match self.levels.last() {
            Some(base) => base
                .matches
                .iter()
                .copied()
                .filter(|&index| hit(index, &query))
                .collect(),
            None if query.is_empty() => (0..len).collect(),
            None => (0..len).filter(|&index| hit(index, &query)).collect(),
        };
        self.levels.push(Level { query, matches });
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
            filter: Narrowing::default(),
        };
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
        let query = self.input.to_lowercase();
        let items = match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items.as_slice(),
            Kind::Input { .. } => &[],
        };
        self.filter.update(query, items.len(), |index, query| {
            items[index].lower_label.contains(query)
        });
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
    use super::{Item, Kind, Narrowing, Purpose, Spec};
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

    fn open_search(state: &mut crate::app::AppState, labels: &[&str]) {
        update(
            state,
            Action::OpenPicker(Spec {
                title: "Find".into(),
                kind: Kind::Search {
                    items: labels
                        .iter()
                        .map(|label| Item::new(*label, *label))
                        .collect(),
                    initial: String::new(),
                },
                purpose: Purpose::AddProject,
            }),
        );
    }

    fn shown(state: &crate::app::AppState, labels: &[&str]) -> Vec<String> {
        let screen = render(state);
        labels
            .iter()
            .filter(|label| {
                screen
                    .lines()
                    .any(|line| line.split('│').any(|cell| cell.trim() == **label))
            })
            .map(|label| (*label).to_owned())
            .collect()
    }

    #[test]
    fn search_narrows_and_widens_again_on_backspace_and_clear() {
        let labels = ["alpha", "alphabet", "Alpine", "beta"];
        let mut state = empty(80, 12);
        open_search(&mut state, &labels);
        type_text(&mut state, "ALP");
        assert_eq!(shown(&state, &labels), ["alpha", "alphabet", "Alpine"]);
        type_text(&mut state, "hab");
        assert_eq!(shown(&state, &labels), ["alphabet"]);
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        assert_eq!(shown(&state, &labels), ["alpha", "alphabet"]);
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        assert_eq!(shown(&state, &labels), ["alpha", "alphabet", "Alpine"]);
        press(&mut state, "ctrl+u");
        assert_eq!(shown(&state, &labels), labels);
        type_text(&mut state, "et");
        assert_eq!(shown(&state, &labels), ["alphabet", "beta"]);
    }

    #[test]
    fn search_follows_context_sensitive_lowercasing_while_typing() {
        // "ΑΣ" lowercases to "ας" with a final sigma, but "ΑΣΑ" lowercases to
        // "ασα", so the longer query matches a label the shorter one rejects.
        let labels = ["ΑΣΑ", "ας", "ΟΔΟΣ"];
        let mut state = empty(80, 12);
        open_search(&mut state, &labels);
        type_text(&mut state, "ΑΣ");
        assert_eq!(shown(&state, &labels), ["ας"]);
        type_text(&mut state, "Α");
        assert_eq!(shown(&state, &labels), ["ΑΣΑ"]);
        press(&mut state, "backspace");
        assert_eq!(shown(&state, &labels), ["ας"]);
        press(&mut state, "ctrl+u");
        type_text(&mut state, "ος");
        assert_eq!(shown(&state, &labels), ["ΟΔΟΣ"]);
    }

    fn brute(labels: &[String], query: &str) -> Vec<usize> {
        (0..labels.len())
            .filter(|&index| labels[index].contains(query))
            .collect()
    }

    #[test]
    fn narrowing_queries_only_rescan_previous_matches() {
        let labels: Vec<String> = (0..10_000)
            .map(|index| format!("item-{index}").to_lowercase())
            .collect();
        let mut filter = Narrowing::default();
        let mut scanned = 0;
        let mut search = |filter: &mut Narrowing, query: &str| {
            filter.update(query.to_owned(), labels.len(), |index, query| {
                scanned += 1;
                labels[index].contains(query)
            });
            assert_eq!(filter.matches(), brute(&labels, query), "query {query:?}");
        };
        search(&mut filter, "");
        search(&mut filter, "item-9");
        search(&mut filter, "item-99");
        search(&mut filter, "item-999");
        search(&mut filter, "item-99");
        search(&mut filter, "item-9");
        search(&mut filter, "");
        drop(search);
        assert_eq!(scanned, 10_000 + 1_111 + 111);
    }

    #[test]
    fn incremental_filtering_matches_a_full_scan_for_any_edit_sequence() {
        let alphabet = ['a', 'B', 'σ', 'Σ', 'ς', 'Α', 'İ', 'i', '̇', '-'];
        let labels: Vec<Item> = [
            "ab", "AB-ab", "ΑΣΑ", "ας", "σας", "İi", "i̇", "Bİa", "-", "ΣΣ",
        ]
        .iter()
        .map(|label| Item::new(*label, *label))
        .collect();
        let lower: Vec<String> = labels.iter().map(|item| item.lower_label.clone()).collect();
        let mut seed = 0x2545_f491_u32;
        let mut filter = Narrowing::default();
        let mut input = String::new();
        for _ in 0..5_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            match seed % 12 {
                0 | 1 => {
                    input.pop();
                }
                2 if seed.is_multiple_of(7) => input.clear(),
                choice => input.push(alphabet[choice as usize % alphabet.len()]),
            }
            if input.chars().count() > 6 {
                input.clear();
            }
            let query = input.to_lowercase();
            filter.update(query.clone(), lower.len(), |index, query| {
                lower[index].contains(query)
            });
            assert_eq!(filter.matches(), brute(&lower, &query), "input {input:?}");
        }
    }
}

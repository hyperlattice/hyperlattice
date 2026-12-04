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
    matches: Vec<Matches>,
}

#[derive(Clone, Debug)]
struct Matches {
    query: String,
    indices: Vec<usize>,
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
            matches: Vec::new(),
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
        while self
            .matches
            .last()
            .is_some_and(|base| !query.contains(base.query.as_str()))
        {
            self.matches.pop();
        }
        if self.matches.last().is_some_and(|base| base.query == query) {
            return;
        }
        let items = match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items.as_slice(),
            Kind::Input { .. } => &[],
        };
        let keep = |index: &usize| items[*index].lower_label.contains(query.as_str());
        let indices = match self.matches.last() {
            Some(base) => base.indices.iter().copied().filter(keep).collect(),
            None if query.is_empty() => (0..items.len()).collect(),
            None => (0..items.len()).filter(keep).collect(),
        };
        self.matches.push(Matches { query, indices });
    }

    fn filtered(&self) -> &[usize] {
        self.matches
            .last()
            .map_or(&[], |matches| matches.indices.as_slice())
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
    use super::{Item, Kind, Purpose, Spec};
    use crate::app::{Action, AppState, Effect, update};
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

    const LABELS: [&str; 14] = [
        "alpha",
        "Alphabet",
        "ALPS",
        "beta",
        "ΟΔΟΣ",
        "ΟΔΟΣΑ",
        "Σοφία",
        "İstanbul",
        "istanbul",
        "Straße",
        "STRASSE",
        "KELVIN",
        "kelvin",
        "café",
    ];

    fn open_search(state: &mut AppState, labels: &[String], initial: &str) {
        let items = labels
            .iter()
            .enumerate()
            .map(|(index, label)| Item::new(label, label).detail(format!("#{index:02}")))
            .collect();
        update(
            state,
            Action::OpenPicker(Spec {
                title: "Find".into(),
                kind: Kind::Search {
                    items,
                    initial: initial.into(),
                },
                purpose: Purpose::AddProject,
            }),
        );
    }

    fn shown(state: &AppState, count: usize) -> Vec<usize> {
        let screen = render(state);
        (0..count)
            .filter(|index| screen.contains(&format!("#{index:02}")))
            .collect()
    }

    fn expected(labels: &[String], input: &str) -> Vec<usize> {
        let query = input.to_lowercase();
        labels
            .iter()
            .enumerate()
            .filter(|(_, label)| label.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect()
    }

    fn labels() -> Vec<String> {
        LABELS.iter().map(|label| label.to_string()).collect()
    }

    #[test]
    fn typing_backspacing_and_clearing_match_a_full_search() {
        let labels = labels();
        let mut state = empty(100, 30);
        open_search(&mut state, &labels, "");
        let mut input = String::new();
        let mut check = |state: &mut AppState, step: &str| {
            match step {
                "backspace" => {
                    press(state, "backspace");
                    input.pop();
                }
                "ctrl+u" => {
                    press(state, "ctrl+u");
                    input.clear();
                }
                text => {
                    type_text(state, text);
                    input.push_str(text);
                }
            }
            assert_eq!(
                shown(state, labels.len()),
                expected(&labels, &input),
                "after {step:?} the query is {input:?}"
            );
        };
        for step in [
            "a",
            "l",
            "p",
            "h",
            "backspace",
            "backspace",
            "s",
            "backspace",
            "x",
            "backspace",
            "backspace",
            "backspace",
            "backspace",
            "ctrl+u",
            "Ο",
            "Δ",
            "Ο",
            "Σ",
            "Α",
            "backspace",
            "backspace",
            "Σ",
            "backspace",
            "ctrl+u",
            "İ",
            "s",
            "backspace",
            "backspace",
            "i",
            "s",
            "t",
            "ctrl+u",
            "STRA",
            "ß",
            "backspace",
            "S",
            "S",
            "ctrl+u",
            "K",
            "E",
            "L",
            "V",
            "backspace",
            "ctrl+u",
            "caf",
            "É",
            "backspace",
            "é",
            "backspace",
            "backspace",
        ] {
            check(&mut state, step);
        }
    }

    #[test]
    fn a_final_sigma_does_not_hide_a_longer_greek_match() {
        let labels = labels();
        let mut state = empty(100, 30);
        open_search(&mut state, &labels, "");
        type_text(&mut state, "ΟΔΟΣ");
        assert_eq!(shown(&state, labels.len()), vec![4]);
        type_text(&mut state, "Α");
        assert_eq!(shown(&state, labels.len()), vec![5]);
        press(&mut state, "backspace");
        assert_eq!(shown(&state, labels.len()), vec![4]);
    }

    #[test]
    fn an_initial_query_and_a_paste_filter_like_typing() {
        let labels = labels();
        let mut state = empty(100, 30);
        open_search(&mut state, &labels, "AL");
        assert_eq!(shown(&state, labels.len()), expected(&labels, "AL"));
        update(&mut state, Action::Paste("pha\n".into()));
        assert_eq!(shown(&state, labels.len()), expected(&labels, "ALpha"));
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        assert_eq!(shown(&state, labels.len()), expected(&labels, "AL"));
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        assert_eq!(shown(&state, labels.len()), expected(&labels, ""));
    }

    #[test]
    fn random_edits_match_a_full_search() {
        let alphabet: Vec<char> = "aAlLpPsSıIİiΣσςΟοΑß é".chars().collect();
        let labels = labels();
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for _ in 0..40 {
            let mut state = empty(100, 30);
            open_search(&mut state, &labels, "");
            let mut input = String::new();
            for _ in 0..30 {
                match next(10) {
                    0..=2 => {
                        press(&mut state, "backspace");
                        input.pop();
                    }
                    3 => {
                        press(&mut state, "ctrl+u");
                        input.clear();
                    }
                    _ => {
                        let c = alphabet[next(alphabet.len())];
                        type_text(&mut state, &c.to_string());
                        input.push(c);
                    }
                }
                assert_eq!(
                    shown(&state, labels.len()),
                    expected(&labels, &input),
                    "the query is {input:?}"
                );
            }
        }
    }

    #[test]
    fn a_large_list_narrows_widens_and_picks_the_right_item() {
        let labels: Vec<String> = (0..20_000).map(|index| format!("item-{index}")).collect();
        let mut state = empty(100, 30);
        open_search(&mut state, &labels, "");
        type_text(&mut state, "item-1999");
        let screen = render(&state);
        assert!(screen.contains("item-1999 "));
        assert!(screen.contains("item-19999"));
        assert!(!screen.contains("item-0 "));
        type_text(&mut state, "9");
        assert!(render(&state).contains("item-19999"));
        assert!(!render(&state).contains("item-1999 "));
        type_text(&mut state, "9");
        assert!(render(&state).contains("No options"));
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        press(&mut state, "backspace");
        let screen = render(&state);
        assert!(screen.contains("item-199 "));
        assert!(screen.contains("item-1990"));
        press(&mut state, "ctrl+u");
        assert!(render(&state).contains("item-0 "));
        type_text(&mut state, "ITEM-12345");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "item-12345".into()
            })]
        );
    }
}

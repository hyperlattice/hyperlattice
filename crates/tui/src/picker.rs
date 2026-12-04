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
    /// Lowercased query that `filtered` currently answers.
    query: String,
    filtered: Vec<usize>,
    /// Exact results for strict prefixes of `query`, shortest first, so narrowing
    /// rescans only prior matches and backspacing restores them without a scan.
    narrowed_from: Vec<(String, Vec<usize>)>,
    #[cfg(test)]
    scanned: usize,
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
            query: input.to_lowercase(),
            input,
            filtered: Vec::new(),
            narrowed_from: Vec::new(),
            #[cfg(test)]
            scanned: 0,
        };
        open.filtered = open.scan(None);
        open
    }

    fn source_items(&self) -> &[Item] {
        match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items,
            Kind::Input { .. } => &[],
        }
    }

    /// Matches `self.query` against `base` (indices already known to match a
    /// prefix of it) or, without a base, against every source item.
    fn scan(&mut self, base: Option<&[usize]>) -> Vec<usize> {
        let items = self.source_items();
        let query = self.query.as_str();
        let matches = |index: &usize| query.is_empty() || items[*index].lower_label.contains(query);
        let filtered: Vec<usize> = match base {
            Some(base) => base.iter().copied().filter(matches).collect(),
            None => (0..items.len()).filter(matches).collect(),
        };
        #[cfg(test)]
        {
            self.scanned += base.map_or(self.source_items().len(), <[usize]>::len);
        }
        filtered
    }

    fn refilter(&mut self) {
        let query = self.input.to_lowercase();
        if query == self.query {
            return;
        }
        // Any label containing `query` also contains each of its prefixes, so a
        // prefix's matches are a superset of ours. Comparing lowercased strings
        // keeps context-sensitive mappings (e.g. final sigma) correct: if
        // lowercasing does not preserve the prefix, we fall back further.
        let previous = std::mem::replace(&mut self.query, query);
        let previous_filtered = std::mem::take(&mut self.filtered);
        if self.query.starts_with(&previous) {
            self.narrowed_from.push((previous, previous_filtered));
        }
        while self
            .narrowed_from
            .last()
            .is_some_and(|(prefix, _)| !self.query.starts_with(prefix.as_str()))
        {
            self.narrowed_from.pop();
        }
        let exact = self
            .narrowed_from
            .last()
            .is_some_and(|(prefix, _)| *prefix == self.query);
        self.filtered = match self.narrowed_from.pop() {
            Some((_, filtered)) if exact => filtered,
            Some((prefix, base)) => {
                let filtered = self.scan(Some(&base));
                self.narrowed_from.push((prefix, base));
                filtered
            }
            None => self.scan(None),
        };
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

    fn search(labels: &[&str]) -> Open {
        Open::new(Spec {
            title: "Search".into(),
            kind: Kind::Search {
                items: labels
                    .iter()
                    .map(|label| Item::new(*label, *label))
                    .collect(),
                initial: String::new(),
            },
            purpose: Purpose::ResumeSession,
        })
    }

    fn expected(open: &Open) -> Vec<usize> {
        let query = open.input.to_lowercase();
        open.source_items()
            .iter()
            .enumerate()
            .filter(|(_, item)| item.label.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect()
    }

    fn scanned_by(open: &mut Open, edit: impl FnOnce(&mut String)) -> usize {
        let before = open.scanned;
        open.edit_input(edit);
        assert_eq!(open.filtered, expected(open), "query {:?}", open.input);
        open.scanned - before
    }

    #[test]
    fn narrowing_a_large_list_only_rescans_previous_matches() {
        let labels: Vec<String> = (0..10_000)
            .map(|index| match index % 1000 {
                0 => format!("Needle-{index}"),
                1..=9 => format!("nest-{index}"),
                _ => format!("item-{index}"),
            })
            .collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mut open = search(&labels);

        assert_eq!(scanned_by(&mut open, |input| input.push('n')), 10_000);
        assert_eq!(open.len(), 100);
        assert_eq!(scanned_by(&mut open, |input| input.push('E')), 100);
        assert_eq!(scanned_by(&mut open, |input| input.push('e')), 100);
        assert_eq!(open.len(), 10);
        assert_eq!(scanned_by(&mut open, |input| input.push_str("dle-9")), 10);
        assert_eq!(open.len(), 1);
        assert_eq!(open.item(0).unwrap().label, "Needle-9000");
    }

    #[test]
    fn backspace_and_clear_restore_results_without_rescanning() {
        let mut open = search(&["alpha", "alphabet", "beta", "Alphorn", "gamma"]);
        for c in "alph".chars() {
            scanned_by(&mut open, |input| input.push(c));
        }
        scanned_by(&mut open, |input| input.push('a'));
        assert_eq!(open.filtered, vec![0, 1]);

        assert_eq!(
            scanned_by(&mut open, |input| {
                input.pop();
            }),
            0
        );
        assert_eq!(open.filtered, vec![0, 1, 3]);
        assert_eq!(
            scanned_by(&mut open, |input| {
                input.pop();
            }),
            0
        );
        assert_eq!(open.filtered, vec![0, 1, 3]);
        assert_eq!(scanned_by(&mut open, |input| input.push_str("HO")), 3);
        assert_eq!(open.filtered, vec![3]);
        assert_eq!(scanned_by(&mut open, String::clear), 0);
        assert_eq!(open.filtered, vec![0, 1, 2, 3, 4]);
        assert_eq!(scanned_by(&mut open, |input| input.push_str("ET")), 5);
        assert_eq!(open.filtered, vec![1, 2]);
    }

    #[test]
    fn unicode_case_mapping_matches_a_full_rescan_after_every_edit() {
        let mut open = search(&[
            "ΟΔΟΣ",
            "οδος",
            "οδοσβ",
            "ΟΔΟΣΒ",
            "İstanbul",
            "istanbul",
            "\u{212A}elvin",
            "kelvin",
            "STRASSE",
            "straße",
        ]);
        let edits: [&dyn Fn(&mut String); 16] = [
            &|input| input.push_str("ΟΔΟ"),
            &|input| input.push('Σ'),
            &|input| input.push('Β'),
            &|input| {
                input.pop();
            },
            &|input| {
                input.pop();
            },
            &|input| input.push('ς'),
            &String::clear,
            &|input| input.push('İ'),
            &|input| input.push('s'),
            &|input| {
                input.pop();
            },
            &|input| {
                input.pop();
            },
            &|input| input.push('\u{212A}'),
            &|input| input.push('E'),
            &String::clear,
            &|input| input.push_str("STRA"),
            &|input| input.push('ß'),
        ];
        for edit in edits {
            scanned_by(&mut open, edit);
        }
        assert_eq!(open.filtered, vec![9]);
    }

    #[test]
    fn typing_through_the_app_filters_and_picks_the_narrowed_item() {
        let mut state = empty(80, 12);
        let items = (0..500)
            .map(|index| {
                let label = format!("session-{index}");
                Item::new(index.to_string(), label)
            })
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
        type_text(&mut state, "SESSION-49");
        press(&mut state, "backspace");
        type_text(&mut state, "99");
        assert!(render(&state).contains("session-499"));
        assert!(!render(&state).contains("session-49 "));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "499".into()
            })]
        );
    }
}

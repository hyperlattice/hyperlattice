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
    levels: Vec<Level>,
}

#[derive(Clone, Debug)]
struct Level {
    input: String,
    query: String,
    matches: Vec<usize>,
}

#[cfg(test)]
thread_local! {
    static LABEL_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn label_matches(item: &Item, query: &str) -> bool {
    #[cfg(test)]
    LABEL_SCANS.with(|scans| scans.set(scans.get() + 1));
    item.lower_label.contains(query)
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
            levels: Vec::new(),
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
        while self
            .levels
            .last()
            .is_some_and(|level| !self.input.starts_with(&level.input))
        {
            self.levels.pop();
        }
        if self
            .levels
            .last()
            .is_some_and(|level| level.input == self.input)
        {
            return;
        }
        let query = self.input.to_lowercase();
        let items = self.source_items();
        let matches = if query.is_empty() {
            (0..items.len()).collect()
        } else {
            match self.levels.last() {
                Some(level) if query.contains(&level.query) => level
                    .matches
                    .iter()
                    .copied()
                    .filter(|&index| label_matches(&items[index], &query))
                    .collect(),
                _ => items
                    .iter()
                    .enumerate()
                    .filter(|(_, item)| label_matches(item, &query))
                    .map(|(index, _)| index)
                    .collect(),
            }
        };
        self.levels.push(Level {
            input: self.input.clone(),
            query,
            matches,
        });
    }

    fn filtered(&self) -> &[usize] {
        self.levels
            .last()
            .map_or(&[], |level| level.matches.as_slice())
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
    use super::{Item, Kind, LABEL_SCANS, Open, Purpose, Spec};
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

    fn search(labels: &[String], initial: &str) -> Open {
        Open::new(Spec {
            title: "Search".into(),
            kind: Kind::Search {
                items: labels.iter().map(|label| Item::new(label, label)).collect(),
                initial: initial.into(),
            },
            purpose: Purpose::AddProject,
        })
    }

    fn shown(open: &Open) -> Vec<String> {
        (0..open.len())
            .filter_map(|index| open.item(index))
            .map(|item| item.label.clone())
            .collect()
    }

    fn expected(labels: &[String], input: &str) -> Vec<String> {
        let query = input.to_lowercase();
        labels
            .iter()
            .filter(|label| label.to_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    fn scans(edit: impl FnOnce()) -> usize {
        let before = LABEL_SCANS.with(|scans| scans.get());
        edit();
        LABEL_SCANS.with(|scans| scans.get()) - before
    }

    #[test]
    fn a_narrowing_query_scans_only_the_previous_matches() {
        let labels: Vec<String> = (0..20_000)
            .map(|index| format!("Project-{index:05}"))
            .collect();
        let mut open = search(&labels, "");
        assert_eq!(open.len(), labels.len());

        assert_eq!(
            scans(|| open.edit_input(|input| input.push('1'))),
            labels.len()
        );
        assert_eq!(shown(&open), expected(&labels, "1"));
        for c in "23".chars() {
            let previous = open.len();
            let scanned = scans(|| open.edit_input(|input| input.push(c)));
            assert_eq!(scanned, previous);
            assert!(scanned < labels.len());
        }
        assert_eq!(shown(&open), expected(&labels, "123"));
        let previous = open.len();
        assert_eq!(scans(|| open.edit_input(|input| input.push('4'))), previous);
        assert_eq!(shown(&open), expected(&labels, "1234"));

        assert_eq!(
            scans(|| open.edit_input(|input| {
                input.pop();
            })),
            0
        );
        assert_eq!(shown(&open), expected(&labels, "123"));
        assert_eq!(
            scans(|| open.edit_input(|input| {
                input.pop();
            })),
            0
        );
        assert_eq!(shown(&open), expected(&labels, "12"));
        assert_eq!(scans(|| open.edit_input(String::clear)), 0);
        assert_eq!(open.len(), labels.len());

        let scanned = scans(|| open.edit_input(|input| input.push_str("PROJECT-1999")));
        assert_eq!(scanned, labels.len());
        assert_eq!(shown(&open), expected(&labels, "project-1999"));
    }

    #[test]
    fn an_initial_query_that_is_backspaced_rescans_from_the_source() {
        let labels: Vec<String> = ["alpha", "alps", "beta", "ALPINE"]
            .map(String::from)
            .to_vec();
        let mut open = search(&labels, "alph");
        assert_eq!(shown(&open), ["alpha"]);
        open.edit_input(|input| {
            input.pop();
        });
        assert_eq!(shown(&open), ["alpha", "alps", "ALPINE"]);
        open.edit_input(|input| input.push('S'));
        assert_eq!(shown(&open), ["alps"]);
        open.edit_input(|input| {
            input.pop();
        });
        assert_eq!(shown(&open), ["alpha", "alps", "ALPINE"]);
    }

    #[test]
    fn incremental_filtering_matches_a_full_scan_for_unicode_edits() {
        let labels: Vec<String> = [
            "ΜΑΣ",
            "ΑΣΑ",
            "οδός",
            "ΟΔΟΣ",
            "İstanbul",
            "istanbul",
            "STRASSE",
            "straße",
            "ǄEMAL",
            "ǆemal",
            "Ωmega",
            "ωmega",
            "plain ascii",
            "ASCII Plain",
            "ﬁle",
            "FILE",
        ]
        .map(String::from)
        .to_vec();
        let alphabet: Vec<char> = "aAsSΣσςΑαİiIßeEǄǅǆΩωlLﬁ ".chars().collect();
        let mut open = search(&labels, "");
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..5_000 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            match seed % 10 {
                0..=5 => {
                    let c = alphabet[(seed >> 8) as usize % alphabet.len()];
                    open.edit_input(|input| input.push(c));
                }
                6..=7 => open.edit_input(|input| {
                    input.pop();
                }),
                8 => {
                    let start = (seed >> 8) as usize % alphabet.len();
                    let text: String = alphabet.iter().cycle().skip(start).take(2).collect();
                    open.edit_input(|input| input.push_str(&text));
                }
                _ => open.edit_input(String::clear),
            }
            if open.input.chars().count() > 6 {
                open.edit_input(String::clear);
            }
            assert_eq!(
                shown(&open),
                expected(&labels, &open.input),
                "{:?}",
                open.input
            );
        }
    }

    #[test]
    fn typing_after_a_final_sigma_still_finds_the_wider_lowercase_match() {
        let mut state = empty(80, 12);
        let items = ["ΜΑΣ", "ΑΣΑ", "ΚΑΛΟ"]
            .map(|label| Item::new(label, label))
            .to_vec();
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
        type_text(&mut state, "ΑΣ");
        let frame = render(&state);
        assert!(frame.contains("ΜΑΣ"));
        assert!(!frame.contains("ΑΣΑ"));
        type_text(&mut state, "Α");
        let frame = render(&state);
        assert!(frame.contains("ΑΣΑ"));
        assert!(!frame.contains("ΜΑΣ"));
        press(&mut state, "backspace");
        let frame = render(&state);
        assert!(frame.contains("ΜΑΣ"));
        assert!(!frame.contains("ΑΣΑ"));
        press(&mut state, "ctrl+u");
        let frame = render(&state);
        assert!(frame.contains("ΜΑΣ") && frame.contains("ΑΣΑ") && frame.contains("ΚΑΛΟ"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "ΜΑΣ".into()
            })]
        );
    }
}

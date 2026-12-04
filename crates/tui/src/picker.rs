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
    filtered_query: String,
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
            input,
            filtered: Vec::new(),
            filtered_query: String::new(),
            #[cfg(test)]
            scanned: 0,
        };
        open.refilter_all(open.input.to_lowercase());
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
        if query == self.filtered_query {
            return;
        }
        // Lowercasing is context-sensitive for some scripts (e.g. Greek final
        // sigma), so compare the lowercased queries rather than the raw input:
        // only a lowercased extension guarantees the matches are a subset.
        if !self.filtered_query.is_empty() && query.starts_with(&self.filtered_query) {
            self.refilter_narrowed(query);
        } else {
            self.refilter_all(query);
        }
    }

    fn refilter_all(&mut self, query: String) {
        let items = match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items.as_slice(),
            Kind::Input { .. } => &[],
        };
        #[cfg(test)]
        {
            self.scanned += items.len();
        }
        self.filtered = items
            .iter()
            .enumerate()
            .filter(|(_, item)| query.is_empty() || item.lower_label.contains(&query))
            .map(|(index, _)| index)
            .collect();
        self.filtered_query = query;
    }

    fn refilter_narrowed(&mut self, query: String) {
        let items = match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items.as_slice(),
            Kind::Input { .. } => &[],
        };
        #[cfg(test)]
        {
            self.scanned += self.filtered.len();
        }
        self.filtered
            .retain(|&index| items[index].lower_label.contains(&query));
        self.filtered_query = query;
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
    use crate::testing::{empty, press, render};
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

    fn search(labels: &[&str], initial: &str) -> Open {
        Open::new(Spec {
            title: "Search".into(),
            kind: Kind::Search {
                items: labels
                    .iter()
                    .map(|label| Item::new(*label, *label))
                    .collect(),
                initial: initial.into(),
            },
            purpose: Purpose::ResumeSession,
        })
    }

    fn labels(open: &Open) -> Vec<&str> {
        (0..open.len())
            .filter_map(|index| open.item(index))
            .map(|item| item.label.as_str())
            .collect()
    }

    fn type_str(open: &mut Open, text: &str) {
        for c in text.chars() {
            open.edit_input(|input| input.push(c));
        }
    }

    fn backspace(open: &mut Open) {
        open.edit_input(|input| {
            input.pop();
        });
    }

    fn expected(source: &[String], query: &str) -> Vec<String> {
        let query = query.to_lowercase();
        source
            .iter()
            .filter(|label| label.to_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    #[test]
    fn narrowing_an_ascii_query_only_rescans_the_previous_matches() {
        let source: Vec<String> = (0..10_000)
            .map(|index| match index % 4 {
                0 => format!("Alpha-{index}"),
                1 => format!("alpine-{index}"),
                2 => format!("beta-{index}"),
                _ => format!("ALPS-{index}"),
            })
            .collect();
        let refs: Vec<&str> = source.iter().map(String::as_str).collect();
        let mut open = search(&refs, "");
        assert_eq!(open.len(), source.len());

        open.scanned = 0;
        type_str(&mut open, "a");
        assert_eq!(open.scanned, source.len());
        let after_a = open.len();

        open.scanned = 0;
        type_str(&mut open, "L");
        assert_eq!(open.scanned, after_a);
        let after_al = open.len();

        open.scanned = 0;
        type_str(&mut open, "p");
        assert_eq!(open.scanned, after_al);
        let after_alp = open.len();

        open.scanned = 0;
        type_str(&mut open, "h");
        assert_eq!(open.scanned, after_alp);
        assert_eq!(labels(&open), expected(&source, "aLph"));
        assert_eq!(open.len(), 2_500);
    }

    #[test]
    fn backspacing_and_clearing_restore_wider_matches() {
        let source: Vec<String> = ["Alpha", "alpine", "Beta", "ALPS", "gamma", "Alphabet"]
            .into_iter()
            .map(String::from)
            .collect();
        let refs: Vec<&str> = source.iter().map(String::as_str).collect();
        let mut open = search(&refs, "");

        type_str(&mut open, "alpha");
        assert_eq!(labels(&open), ["Alpha", "Alphabet"]);
        backspace(&mut open);
        backspace(&mut open);
        assert_eq!(labels(&open), ["Alpha", "alpine", "ALPS", "Alphabet"]);
        backspace(&mut open);
        assert_eq!(labels(&open), expected(&source, "al"));
        type_str(&mut open, "pS");
        assert_eq!(labels(&open), ["ALPS"]);
        type_str(&mut open, "x");
        assert!(labels(&open).is_empty());
        backspace(&mut open);
        assert_eq!(labels(&open), ["ALPS"]);
        open.edit_input(String::clear);
        assert_eq!(labels(&open), refs);
        type_str(&mut open, "ma");
        assert_eq!(labels(&open), ["gamma"]);
    }

    #[test]
    fn an_initial_search_query_filters_and_narrows() {
        let mut open = search(&["main", "maintenance", "feature/main-ui", "dev"], "MAIN");
        assert_eq!(labels(&open), ["main", "maintenance", "feature/main-ui"]);
        type_str(&mut open, "t");
        assert_eq!(labels(&open), ["maintenance"]);
        backspace(&mut open);
        backspace(&mut open);
        assert_eq!(labels(&open), ["main", "maintenance", "feature/main-ui"]);
    }

    #[test]
    fn context_sensitive_unicode_lowercasing_still_matches_correctly() {
        // "ΑΣ" lowercases to "ας" (final sigma) but "ΑΣΑ" to "ασα", so the
        // longer query is not a narrowing of the shorter one.
        let source: Vec<String> = ["ΑΣ", "ΑΣΑ", "Straße", "STRASSE", "İstanbul", "ǅemal"]
            .into_iter()
            .map(String::from)
            .collect();
        let refs: Vec<&str> = source.iter().map(String::as_str).collect();
        let mut open = search(&refs, "");

        type_str(&mut open, "ΑΣ");
        assert_eq!(labels(&open), expected(&source, "ΑΣ"));
        assert_eq!(labels(&open), ["ΑΣ"]);
        type_str(&mut open, "Α");
        assert_eq!(labels(&open), expected(&source, "ΑΣΑ"));
        assert_eq!(labels(&open), ["ΑΣΑ"]);
        backspace(&mut open);
        assert_eq!(labels(&open), ["ΑΣ"]);

        open.edit_input(String::clear);
        for query in ["STRA", "straß", "İ", "i̇st", "Ǆ", "ǆe"] {
            open.edit_input(String::clear);
            type_str(&mut open, query);
            assert_eq!(labels(&open), expected(&source, query), "query {query:?}");
        }
    }

    #[test]
    fn typing_matches_a_full_rescan_after_every_edit() {
        let source: Vec<String> = (0..300)
            .map(|index| {
                format!(
                    "Item-{index:03}-{}",
                    ["Σa", "ßx", "Kelvin K", "zz"][index % 4]
                )
            })
            .collect();
        let refs: Vec<&str> = source.iter().map(String::as_str).collect();
        let mut open = search(&refs, "");
        let edits: &[Option<char>] = &[
            Some('i'),
            Some('T'),
            Some('e'),
            Some('m'),
            Some('-'),
            Some('0'),
            None,
            None,
            Some('-'),
            Some('1'),
            Some('2'),
            None,
            Some('3'),
            Some('-'),
            Some('Σ'),
            None,
            Some('k'),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some('σ'),
            Some('A'),
        ];
        for edit in edits {
            match edit {
                Some(c) => type_str(&mut open, &c.to_string()),
                None => backspace(&mut open),
            }
            assert_eq!(
                labels(&open),
                expected(&source, &open.input),
                "query {:?}",
                open.input
            );
        }
    }
}

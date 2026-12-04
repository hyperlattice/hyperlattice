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
    query: String,
    narrowed: Vec<Narrowing>,
    #[cfg(test)]
    scanned: std::cell::Cell<usize>,
}

/// A query typed earlier in the current narrowing run, with its matches.
#[derive(Clone, Debug)]
struct Narrowing {
    query: String,
    filtered: Vec<usize>,
}

const NARROWING_DEPTH: usize = 32;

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
            query: String::new(),
            narrowed: Vec::new(),
            #[cfg(test)]
            scanned: std::cell::Cell::new(0),
        };
        open.rescan(open.lowered_input());
        open
    }

    fn source_items(&self) -> &[Item] {
        match &self.spec.kind {
            Kind::List(items) | Kind::Search { items, .. } => items,
            Kind::Input { .. } => &[],
        }
    }

    fn lowered_input(&self) -> String {
        if self.input.is_ascii() {
            self.input.to_ascii_lowercase()
        } else {
            self.input.to_lowercase()
        }
    }

    fn refilter(&mut self) {
        let query = self.lowered_input();
        if query == self.query {
            return;
        }
        // Lowercasing is not monotonic for every script (Greek final sigma), so only
        // the lowered query containing an earlier lowered query proves the new
        // matches are a subset of the earlier ones.
        if query.contains(self.query.as_str()) {
            let filtered = self.matching(&query, &self.filtered);
            self.narrowed.push(Narrowing {
                query: std::mem::replace(&mut self.query, query),
                filtered: std::mem::replace(&mut self.filtered, filtered),
            });
            if self.narrowed.len() > NARROWING_DEPTH {
                self.narrowed.remove(0);
            }
            return;
        }
        while let Some(earlier) = self.narrowed.pop() {
            if earlier.query == query {
                self.query = earlier.query;
                self.filtered = earlier.filtered;
                return;
            }
            if query.contains(earlier.query.as_str()) {
                self.filtered = self.matching(&query, &earlier.filtered);
                self.query = query;
                self.narrowed.push(earlier);
                return;
            }
        }
        self.rescan(query);
    }

    fn rescan(&mut self, query: String) {
        self.narrowed.clear();
        #[cfg(test)]
        self.scanned
            .set(self.scanned.get() + self.source_items().len());
        self.filtered = self
            .source_items()
            .iter()
            .enumerate()
            .filter(|(_, item)| query.is_empty() || item.lower_label.contains(query.as_str()))
            .map(|(index, _)| index)
            .collect();
        self.query = query;
    }

    fn matching(&self, query: &str, candidates: &[usize]) -> Vec<usize> {
        #[cfg(test)]
        self.scanned.set(self.scanned.get() + candidates.len());
        let items = self.source_items();
        candidates
            .iter()
            .copied()
            .filter(|index| items[*index].lower_label.contains(query))
            .collect()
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
    use super::{Item, Kind, NARROWING_DEPTH, Open, Purpose, Spec};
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
            purpose: Purpose::ImportPath,
        })
    }

    fn rescanned(open: &Open) -> Vec<usize> {
        let query = open.input.to_lowercase();
        open.source_items()
            .iter()
            .enumerate()
            .filter(|(_, item)| item.label.to_lowercase().contains(&query))
            .map(|(index, _)| index)
            .collect()
    }

    fn backspace(input: &mut String) {
        input.pop();
    }

    fn scanned_by(open: &mut Open, edit: impl FnOnce(&mut String)) -> usize {
        let before = open.scanned.get();
        open.edit_input(edit);
        assert_eq!(open.filtered, rescanned(open), "query {:?}", open.input);
        open.scanned.get() - before
    }

    #[test]
    fn narrowing_ascii_queries_only_rescan_previous_matches() {
        let labels: Vec<String> = (0..10_000).map(|index| format!("Item-{index}")).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let mut open = search(&labels, "");
        assert_eq!(open.scanned.get(), labels.len());

        assert_eq!(scanned_by(&mut open, |input| input.push('I')), 10_000);
        assert_eq!(
            scanned_by(&mut open, |input| input.push_str("tem-")),
            10_000
        );
        assert_eq!(scanned_by(&mut open, |input| input.push('7')), 10_000);
        assert_eq!(open.len(), 1_111);
        assert_eq!(scanned_by(&mut open, |input| input.push('7')), 1_111);
        assert_eq!(open.len(), 111);
        assert_eq!(scanned_by(&mut open, |input| input.push('7')), 111);
        assert_eq!(open.len(), 11);

        assert_eq!(scanned_by(&mut open, backspace), 0);
        assert_eq!(open.len(), 111);
        assert_eq!(scanned_by(&mut open, backspace), 0);
        assert_eq!(open.len(), 1_111);
        assert_eq!(scanned_by(&mut open, |input| input.push('1')), 1_111);
        assert_eq!(scanned_by(&mut open, String::clear), 0);
        assert_eq!(open.len(), labels.len());
        assert_eq!(scanned_by(&mut open, |input| input.push('x')), 10_000);
        assert_eq!(open.len(), 0);
    }

    #[test]
    fn context_sensitive_lowercasing_does_not_drop_matches() {
        let mut open = search(&["ΑΣ", "ΑΣΑ", "ΟΔΟΣ", "İstanbul", "Straße"], "");
        for c in "ΑΣΑ".chars() {
            scanned_by(&mut open, |input| input.push(c));
        }
        assert_eq!(open.filtered, vec![1]);
        scanned_by(&mut open, backspace);
        assert_eq!(open.filtered, vec![0]);
        scanned_by(&mut open, String::clear);
        for c in "İst".chars() {
            scanned_by(&mut open, |input| input.push(c));
        }
        assert_eq!(open.filtered, vec![3]);
        scanned_by(&mut open, |input| *input = "STRASSE".into());
        assert!(open.filtered.is_empty());
        scanned_by(&mut open, |input| *input = "STRAẞE".into());
        assert_eq!(open.filtered, vec![4]);
    }

    #[test]
    fn deep_queries_and_backspacing_past_the_cached_steps_stay_correct() {
        let long = "a".repeat(NARROWING_DEPTH * 2);
        let labels = [long.as_str(), "a", "b", "aab"];
        let mut open = search(&labels, "a");
        for _ in 1..long.len() {
            scanned_by(&mut open, |input| input.push('a'));
        }
        assert_eq!(open.filtered, vec![0]);
        while !open.input.is_empty() {
            scanned_by(&mut open, backspace);
        }
        assert_eq!(open.filtered, vec![0, 1, 2, 3]);
    }

    #[test]
    fn random_edits_match_a_full_rescan() {
        let labels = [
            "alpha", "ALPHABET", "Beta", "ΑΣ", "ΑΣΑ", "σας", "ΟΔΟΣ", "İi", "ıI", "Straße",
            "STRASSE", "ǅemal", "ǆ", "ab ΣΑ", "",
        ];
        let alphabet: Vec<char> = "aAbBlpΣσςΑαİiIıßSsǅǆ ".chars().collect();
        let mut open = search(&labels, "");
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |bound: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % bound as u64) as usize
        };
        for _ in 0..5_000 {
            match next(10) {
                0..=5 => {
                    let c = alphabet[next(alphabet.len())];
                    scanned_by(&mut open, |input| input.push(c));
                }
                6..=8 => {
                    scanned_by(&mut open, backspace);
                }
                _ => {
                    scanned_by(&mut open, String::clear);
                }
            }
        }
    }
}

use crate::app::{Action, UpdateCx, ViewCx};
use crate::theme::Role;
use crate::ui;
use hl_core::{AccountId, LoginMethod, ProjectId, ProviderId, SessionId, fold_search_text};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use ratatui::style::Modifier;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub title: String,
    pub kind: Kind,
    pub purpose: Purpose,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    List(Vec<Item>),
    Search { items: Arc<[Item]>, initial: String },
    Input { initial: String },
    LiteralInput { initial: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub value: String,
    pub label: String,
    pub detail: String,
    pub header: bool,
    pub checked: bool,
    search_label: Option<Box<str>>,
    folded_label: Option<Box<str>>,
    folded_detail: Option<Box<str>>,
}

impl Item {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            value: value.into(),
            header: false,
            checked: false,
            search_label: None,
            folded_label: folded_non_ascii(&label),
            label,
            detail: String::new(),
            folded_detail: None,
        }
    }

    pub fn header(label: impl Into<String>) -> Self {
        let label = label.into();
        Self {
            value: String::new(),
            header: true,
            checked: false,
            search_label: None,
            folded_label: folded_non_ascii(&label),
            label,
            detail: String::new(),
            folded_detail: None,
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self.folded_detail = folded_non_ascii(&self.detail);
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn search(mut self, text: &str) -> Self {
        self.search_label = Some(text.into());
        self.folded_label = folded_non_ascii(text);
        self
    }

    fn matches(&self, query: &str) -> bool {
        let label = self.search_label.as_deref().unwrap_or(&self.label);
        contains_case_insensitive(label, self.folded_label.as_deref(), query)
            || contains_case_insensitive(&self.detail, self.folded_detail.as_deref(), query)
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
    OpenSession,
    GlobalSearch,
    GlobalSearchResult,
    Recall,
    RecallResult,
    UnarchiveSession,
    SnoozeSession(SessionId),
    SnoozeCustomInput(SessionId),
    WakeSession,
    ComparePrompt,
    Compare,
    RenameSession(SessionId),
    TagSession(SessionId),
    SessionNote(SessionId),
    AddTagInput(SessionId),
    UntagSession(SessionId),
    FilterTag,
    DeleteSession(SessionId),
    MoveSession(SessionId),
    HandoffSession(SessionId),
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
    ClipboardHistory,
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
    GitPrApprove {
        cwd: std::path::PathBuf,
        target: Option<String>,
    },
    GitPrMergeMethod {
        cwd: std::path::PathBuf,
        auto: bool,
        target: Option<String>,
    },
    GitPrAutoMergeDisable {
        cwd: std::path::PathBuf,
        target: Option<String>,
    },
    PullRequestStatus {
        cwd: std::path::PathBuf,
        target: String,
    },
    ApprovePullRequest {
        session: SessionId,
        cwd: std::path::PathBuf,
    },
    MergePullRequest {
        session: SessionId,
        cwd: std::path::PathBuf,
        number: u64,
        head: String,
    },
    PullRequestReviewVerdict {
        session: SessionId,
        cwd: std::path::PathBuf,
        number: u64,
        head: String,
    },
    PullRequestReviewBody {
        session: SessionId,
        cwd: std::path::PathBuf,
        number: u64,
        head: String,
        verdict: String,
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

fn folded_non_ascii(text: &str) -> Option<Box<str>> {
    (!text.is_ascii()).then(|| fold_search_text(text).into_boxed_str())
}

fn ascii_contains_case_insensitive(text: &str, query: &str) -> bool {
    let text = text.as_bytes();
    let query = query.as_bytes();
    let Some((&first, rest)) = query.split_first() else {
        return true;
    };
    let first = first.to_ascii_lowercase();
    let upper = first.to_ascii_uppercase();
    let mut offset = 0;
    while offset + query.len() <= text.len() {
        let end = text.len() - query.len() + 1;
        let Some(found) = memchr::memchr2(first, upper, &text[offset..end]) else {
            return false;
        };
        let start = offset + found;
        if text[start + 1..start + query.len()].eq_ignore_ascii_case(rest) {
            return true;
        }
        offset = start + 1;
    }
    false
}

fn contains_case_insensitive(text: &str, lowercase: Option<&str>, query: &str) -> bool {
    if text.is_ascii() {
        return query.is_ascii() && ascii_contains_case_insensitive(text, query);
    }
    lowercase.is_some_and(|text| text.contains(query))
}

#[derive(Clone, Debug)]
struct Open {
    spec: Spec,
    selected: usize,
    input: String,
    filtered: Vec<usize>,
}

impl Open {
    fn new(spec: Spec) -> Self {
        let input = match &spec.kind {
            Kind::Input { initial }
            | Kind::LiteralInput { initial }
            | Kind::Search { initial, .. } => initial.clone(),
            Kind::List(_) => String::new(),
        };
        let mut open = Self {
            spec,
            selected: 0,
            input,
            filtered: Vec::new(),
        };
        open.refilter(false);
        if let Some(checked) = open.filtered.iter().position(|index| {
            open.source_items()
                .get(*index)
                .is_some_and(|i| !i.header && i.checked)
        }) {
            open.selected = checked;
        }
        open
    }

    fn source_items(&self) -> &[Item] {
        match &self.spec.kind {
            Kind::List(items) => items.as_slice(),
            Kind::Search { items, .. } => items.as_ref(),
            Kind::Input { .. } | Kind::LiteralInput { .. } => &[],
        }
    }

    fn has_headers(&self) -> bool {
        self.source_items().iter().any(|item| item.header)
    }

    fn is_selectable(&self, filtered_index: usize) -> bool {
        self.item(filtered_index).is_some_and(|item| !item.header)
    }

    fn first_selectable(&self) -> usize {
        self.filtered
            .iter()
            .position(|index| self.source_items().get(*index).is_some_and(|i| !i.header))
            .unwrap_or(0)
    }

    fn move_down(&mut self, steps: usize) {
        let mut pos = self.selected;
        let mut remaining = steps;
        while remaining > 0 {
            let Some(next) = ((pos + 1)..self.filtered.len()).find(|&i| self.is_selectable(i))
            else {
                break;
            };
            pos = next;
            remaining -= 1;
        }
        self.selected = pos;
    }

    fn move_up(&mut self, steps: usize) {
        let mut pos = self.selected;
        let mut remaining = steps;
        while remaining > 0 {
            let Some(prev) = (0..pos).rev().find(|&i| self.is_selectable(i)) else {
                break;
            };
            pos = prev;
            remaining -= 1;
        }
        self.selected = pos;
    }

    fn wrap_next(&mut self) {
        let count = self.filtered.len();
        if count == 0 {
            return;
        }
        if let Some(next) = ((self.selected + 1)..count)
            .chain(0..=self.selected)
            .find(|&i| self.is_selectable(i))
        {
            self.selected = next;
        }
    }

    fn wrap_prev(&mut self) {
        let count = self.filtered.len();
        if count == 0 {
            return;
        }
        if let Some(prev) = (0..self.selected)
            .rev()
            .chain((self.selected..count).rev())
            .find(|&i| self.is_selectable(i))
        {
            self.selected = prev;
        }
    }

    fn refilter(&mut self, narrowed: bool) {
        let query = fold_search_text(&self.input);
        let has_headers = self.has_headers();
        if !has_headers && narrowed && query.is_ascii() && !query.is_empty() {
            let items = match &self.spec.kind {
                Kind::List(items) => items.as_slice(),
                Kind::Search { items, .. } => items.as_ref(),
                Kind::Input { .. } | Kind::LiteralInput { .. } => &[],
            };
            self.filtered
                .retain(|index| items.get(*index).is_some_and(|item| item.matches(&query)));
        } else if has_headers {
            let mut out = Vec::new();
            let mut pending_header: Option<usize> = None;
            for (index, item) in self.source_items().iter().enumerate() {
                if item.header {
                    pending_header = Some(index);
                } else if query.is_empty() || item.matches(&query) {
                    if let Some(header) = pending_header.take() {
                        out.push(header);
                    }
                    out.push(index);
                }
            }
            self.filtered = out;
        } else {
            self.filtered = self
                .source_items()
                .iter()
                .enumerate()
                .filter(|(_, item)| query.is_empty() || item.matches(&query))
                .map(|(index, _)| index)
                .collect();
        }
        if !self.is_selectable(self.selected) {
            self.selected = self.first_selectable();
        }
    }

    fn len(&self) -> usize {
        self.filtered.len()
    }

    fn item(&self, index: usize) -> Option<&Item> {
        self.filtered
            .get(index)
            .and_then(|source| self.source_items().get(*source))
    }

    fn edit_input(&mut self, narrowed: bool, edit: impl FnOnce(&mut String)) {
        edit(&mut self.input);
        self.selected = 0;
        self.refilter(narrowed);
    }

    fn input_row(&self) -> bool {
        matches!(
            self.spec.kind,
            Kind::Input { .. } | Kind::LiteralInput { .. } | Kind::Search { .. }
        )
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
    ReplaceSearch { purpose: Purpose, items: Vec<Item> },
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

fn bounds(open: &Open, area: Rect) -> Rect {
    let grouped = open.has_headers();
    let rows = match &open.spec.kind {
        Kind::List(items) => items.len().max(1),
        Kind::Search { items, .. } => items.len().max(1).saturating_add(1),
        Kind::Input { .. } | Kind::LiteralInput { .. } => 1,
    };
    let width = if grouped { 72 } else { 64 };
    let max_rows = if grouped { 20 } else { 16 };
    ui::centered(area, width, rows.min(max_rows) as u16 + 2)
}

fn first_visible(selected: usize, inner: Rect) -> usize {
    (selected + 1).saturating_sub(usize::from(inner.height))
}

fn pick(state: &mut State) -> Vec<Action> {
    let Some(open) = state.open.as_ref() else {
        return Vec::new();
    };
    let value = match &open.spec.kind {
        Kind::List(_) | Kind::Search { .. } => open
            .item(open.selected)
            .filter(|item| !item.header)
            .map(|item| item.value.clone()),
        Kind::Input { .. } => Some(open.input.trim().to_owned()),
        Kind::LiteralInput { .. } => Some(open.input.clone()),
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
        Msg::ReplaceSearch { purpose, items } => {
            if let Some(open) = &mut state.open
                && open.spec.purpose == purpose
                && matches!(open.spec.kind, Kind::Search { .. })
            {
                let selected = open.item(open.selected).map(|item| item.value.clone());
                if let Kind::Search { items: old, .. } = &mut open.spec.kind {
                    *old = items.into();
                }
                open.refilter(false);
                open.selected = selected
                    .and_then(|value| {
                        open.filtered.iter().position(|index| {
                            open.source_items()
                                .get(*index)
                                .is_some_and(|item| item.value == value)
                        })
                    })
                    .unwrap_or_else(|| open.selected.min(open.len().saturating_sub(1)));
            }
        }
        Msg::Paste(text) => {
            if let Some(open) = &mut state.open
                && open.input_row()
            {
                open.edit_input(true, |input| {
                    input.extend(text.chars().filter(|c| !c.is_control()))
                });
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
                        if index < count && open.is_selectable(index) {
                            open.selected = index;
                            return pick(state);
                        }
                    }
                    MouseEventKind::ScrollUp => open.move_up(1),
                    MouseEventKind::ScrollDown => open.move_down(1),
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
                    open.move_down(1);
                }
                (Kind::List(_) | Kind::Search { .. }, KeyCode::Up) => {
                    open.move_up(1);
                }
                (Kind::List(_) | Kind::Search { .. }, KeyCode::PageDown) => {
                    open.move_down(8);
                }
                (Kind::List(_) | Kind::Search { .. }, KeyCode::PageUp) => {
                    open.move_up(8);
                }
                (Kind::Search { .. }, KeyCode::Char('r'))
                    if key.modifiers == KeyModifiers::CONTROL =>
                {
                    open.wrap_next();
                }
                (Kind::Search { .. }, KeyCode::Char('s'))
                    if key.modifiers == KeyModifiers::CONTROL =>
                {
                    open.wrap_prev();
                }
                (
                    Kind::Input { .. } | Kind::LiteralInput { .. } | Kind::Search { .. },
                    KeyCode::Char('u'),
                ) if key.modifiers == KeyModifiers::CONTROL => {
                    open.edit_input(false, String::clear);
                }
                (_, KeyCode::Enter) => return pick(state),
                (
                    Kind::Input { .. } | Kind::LiteralInput { .. } | Kind::Search { .. },
                    KeyCode::Backspace,
                ) => {
                    open.edit_input(false, |input| {
                        input.pop();
                    });
                }
                (
                    Kind::Input { .. } | Kind::LiteralInput { .. } | Kind::Search { .. },
                    KeyCode::Char(c),
                ) if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    open.edit_input(true, |input| input.push(c));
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
    let grouped = open.has_headers();
    let first = first_visible(open.selected, list);
    for (row, item) in (list.y..list.bottom()).zip(
        open.filtered
            .iter()
            .skip(first)
            .filter_map(|index| open.source_items().get(*index)),
    ) {
        if item.header {
            let header_style = cx.theme.fg(Role::Accent).add_modifier(Modifier::BOLD);
            let (x, _) = buf.set_stringn(
                inner.x,
                row,
                format!(" {}", item.label),
                inner.width as usize,
                header_style,
            );
            if !item.detail.is_empty() {
                let left = inner.right().saturating_sub(x) as usize;
                buf.set_stringn(
                    x,
                    row,
                    format!("  {}", item.detail),
                    left,
                    cx.theme.fg(Role::TextMuted),
                );
            }
            continue;
        }
        let selected = first + usize::from(row - list.y) == open.selected;
        let style = if selected {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(inner.x, row, inner.width, 1), style);
        let prefix = match (grouped, item.checked) {
            (true, true) => "  ✓ ",
            (true, false) => "    ",
            (false, true) => " ✓ ",
            (false, false) => " ",
        };
        let (x, _) = buf.set_stringn(
            inner.x,
            row,
            format!("{prefix}{}", item.label),
            inner.width as usize,
            style,
        );
        if !item.detail.is_empty() {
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

#[cfg(test)]
mod tests {
    use super::{Item, Kind, Purpose, Spec};
    use crate::app::{Action, Effect, update};
    use crate::testing::{empty, press, render, type_text};
    use hl_core::{EngineCommand, fold_search_text};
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

    #[test]
    fn unicode_case_changes_refilter_from_all_items() {
        let mut state = empty(80, 10);
        update(
            &mut state,
            Action::OpenPicker(Spec {
                title: "Choose".into(),
                kind: Kind::Search {
                    items: vec![Item::new("ost", "ΟΣΤ")].into(),
                    initial: String::new(),
                },
                purpose: Purpose::AddProject,
            }),
        );
        type_text(&mut state, "ΟΣΤ");
        assert!(render(&state).contains("ΟΣΤ"));
    }

    #[test]
    fn accented_items_match_unaccented_decomposed_and_curly_queries() {
        let item = Item::new("cafe", "Créer sur Ada’s Mac");
        for query in ["creer", "Cre\u{0301}er", "ada's", "ada’s"] {
            assert!(item.matches(&fold_search_text(query)), "{query}");
        }
    }

    #[test]
    fn ascii_items_do_not_duplicate_lowercase_search_text() {
        let item = Item::new("value", "Session title").detail("Project detail");
        assert!(item.folded_label.is_none());
        assert!(item.folded_detail.is_none());
        assert!(item.matches("session"));
        assert!(item.matches("project"));
    }

    #[test]
    fn non_ascii_items_match_unaccented_and_curly_apostrophe_queries() {
        let accented = Item::new("value", "Créer une discussion");
        assert!(accented.matches("creer"));
        let curly = Item::new("value", "l’atelier");
        assert!(curly.matches("l'atelier"));
    }

    #[test]
    fn search_narrows_and_widens_without_losing_matches() {
        let mut state = empty(80, 10);
        update(
            &mut state,
            Action::OpenPicker(Spec {
                title: "Choose".into(),
                kind: Kind::Search {
                    items: vec![
                        Item::new("apple", "apple"),
                        Item::new("application", "application"),
                        Item::new("banana", "banana"),
                    ]
                    .into(),
                    initial: String::new(),
                },
                purpose: Purpose::AddProject,
            }),
        );
        type_text(&mut state, "appl");
        let screen = render(&state);
        assert!(screen.contains("apple"));
        assert!(screen.contains("application"));
        assert!(!screen.contains("banana"));
        for _ in 0..3 {
            press(&mut state, "backspace");
        }
        let screen = render(&state);
        assert!(screen.contains("apple"));
        assert!(screen.contains("application"));
        assert!(screen.contains("banana"));
    }

    #[test]
    fn grouped_headers_skip_navigation_and_filter_empty_sections() {
        let mut state = empty(80, 14);
        update(
            &mut state,
            Action::OpenPicker(Spec {
                title: "Model".into(),
                kind: Kind::Search {
                    items: vec![
                        Item::header("Codex Main").detail("active"),
                        Item::new("gpt-5.4", "GPT-5.4")
                            .search("GPT-5.4 gpt-5.4 Codex Main")
                            .checked(true),
                        Item::header("Claude Main"),
                        Item::new("claude-opus-4-6", "Claude Opus 4.6")
                            .search("Claude Opus 4.6 claude-opus-4-6 Claude Main"),
                    ]
                    .into(),
                    initial: String::new(),
                },
                purpose: Purpose::AddProject,
            }),
        );
        let screen = render(&state);
        assert!(screen.contains("Codex Main"));
        assert!(screen.contains("✓ GPT-5.4"));
        assert!(screen.contains("Claude Main"));
        assert!(screen.contains("Claude Opus 4.6"));

        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddProject {
                root: "claude-opus-4-6".into()
            })]
        );
    }
}

use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::layout::review_body;
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget};
use std::path::PathBuf;

const MAX_QUOTE_LINES: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub status: [u8; 2],
    pub path: PathBuf,
    pub previous: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    Status,
    Patch(Change),
    Stage(PathBuf),
    Unstage(PathBuf),
    Discard(PathBuf),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Source {
    #[default]
    Git,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: u64,
    pub cwd: PathBuf,
    pub query: Query,
}

#[derive(Clone, Debug)]
pub enum Reply {
    Status { root: PathBuf, files: Vec<Change> },
    Patch(String),
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Loaded(u64, Result<Reply, String>),
    Picked { tag: String, value: String },
}

#[derive(Default)]
pub struct State {
    generation: u64,
    open: Option<Review>,
}

struct Review {
    cwd: PathBuf,
    source: Source,
    files: Vec<Change>,
    selected: usize,
    page: Page,
    pending: bool,
    error: Option<String>,
    search: Option<String>,
}

enum Page {
    Files,
    Patch(PatchView),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PatchSection {
    Staged,
    Unstaged,
    Untracked,
}

impl PatchSection {
    fn label(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Unstaged => "unstaged",
            Self::Untracked => "untracked",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineKind {
    Section(PatchSection),
    Meta,
    NoNewline,
    HunkHeader,
    Context,
    Add,
    Remove,
    BinaryNotice,
}

impl LineKind {
    fn is_quotable(self) -> bool {
        matches!(self, Self::Context | Self::Add | Self::Remove)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PatchLine {
    text: String,
    kind: LineKind,
    section: Option<PatchSection>,
    hunk: Option<usize>,
    old_line: Option<usize>,
    new_line: Option<usize>,
}

#[derive(Clone, Debug)]
struct PatchView {
    lines: Vec<PatchLine>,
    binary: bool,
    multi_section: bool,
    max_line_num: usize,
    cursor: usize,
    anchor: Option<usize>,
    scroll: usize,
    col: u16,
    search_matches: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HunkHeader {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
}

#[derive(Clone, Copy, Debug)]
struct HunkTracker {
    id: usize,
    old_line: usize,
    new_line: usize,
    old_remaining: usize,
    new_remaining: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Quote {
    label: String,
    block: String,
}

fn fold_patch_search(text: &str) -> String {
    hl_core::fold_search_text_preserving_punctuation(text).replace('ς', "σ")
}

impl PatchView {
    fn parse(text: &str) -> Self {
        let mut lines = Vec::new();
        let mut current_section = None;
        let mut seen_sections = Vec::new();
        let mut hunk_id = 0usize;
        let mut active_hunk: Option<HunkTracker> = None;
        let mut in_combined_hunk = false;
        let mut in_binary_payload = false;
        let mut binary = false;
        let mut max_line_num = 0usize;

        let mut raw_lines = text.lines().peekable();
        while let Some(raw_line) = raw_lines.next() {
            if let Some(hunk) = &mut active_hunk {
                if hunk.old_remaining == 0 && hunk.new_remaining == 0 {
                    if raw_line.starts_with('\\') {
                        lines.push(PatchLine {
                            text: raw_line.to_owned(),
                            kind: LineKind::NoNewline,
                            section: current_section,
                            hunk: Some(hunk.id),
                            old_line: None,
                            new_line: None,
                        });
                        continue;
                    }
                    active_hunk = None;
                } else {
                    match raw_line.as_bytes().first() {
                        Some(b' ') if hunk.old_remaining > 0 && hunk.new_remaining > 0 => {
                            let old = hunk.old_line;
                            let new = hunk.new_line;
                            max_line_num = max_line_num.max(old).max(new);
                            hunk.old_line += 1;
                            hunk.new_line += 1;
                            hunk.old_remaining -= 1;
                            hunk.new_remaining -= 1;
                            lines.push(PatchLine {
                                text: raw_line.to_owned(),
                                kind: LineKind::Context,
                                section: current_section,
                                hunk: Some(hunk.id),
                                old_line: Some(old),
                                new_line: Some(new),
                            });
                            continue;
                        }
                        None if hunk.old_remaining > 0
                            && hunk.new_remaining > 0
                            && raw_lines.peek() != Some(&"Patch truncated.") =>
                        {
                            let old = hunk.old_line;
                            let new = hunk.new_line;
                            max_line_num = max_line_num.max(old).max(new);
                            hunk.old_line += 1;
                            hunk.new_line += 1;
                            hunk.old_remaining -= 1;
                            hunk.new_remaining -= 1;
                            lines.push(PatchLine {
                                text: raw_line.to_owned(),
                                kind: LineKind::Context,
                                section: current_section,
                                hunk: Some(hunk.id),
                                old_line: Some(old),
                                new_line: Some(new),
                            });
                            continue;
                        }
                        Some(b'+') if hunk.new_remaining > 0 => {
                            let new = hunk.new_line;
                            max_line_num = max_line_num.max(new);
                            hunk.new_line += 1;
                            hunk.new_remaining -= 1;
                            lines.push(PatchLine {
                                text: raw_line.to_owned(),
                                kind: LineKind::Add,
                                section: current_section,
                                hunk: Some(hunk.id),
                                old_line: None,
                                new_line: Some(new),
                            });
                            continue;
                        }
                        Some(b'-') if hunk.old_remaining > 0 => {
                            let old = hunk.old_line;
                            max_line_num = max_line_num.max(old);
                            hunk.old_line += 1;
                            hunk.old_remaining -= 1;
                            lines.push(PatchLine {
                                text: raw_line.to_owned(),
                                kind: LineKind::Remove,
                                section: current_section,
                                hunk: Some(hunk.id),
                                old_line: Some(old),
                                new_line: None,
                            });
                            continue;
                        }
                        Some(b'\\') => {
                            lines.push(PatchLine {
                                text: raw_line.to_owned(),
                                kind: LineKind::NoNewline,
                                section: current_section,
                                hunk: Some(hunk.id),
                                old_line: None,
                                new_line: None,
                            });
                            continue;
                        }
                        _ => {
                            active_hunk = None;
                        }
                    }
                }
            }

            if let Some(section) = match raw_line {
                "Staged" => Some(PatchSection::Staged),
                "Unstaged" => Some(PatchSection::Unstaged),
                "Untracked" => Some(PatchSection::Untracked),
                _ => None,
            } {
                in_combined_hunk = false;
                in_binary_payload = false;
                current_section = Some(section);
                if !seen_sections.contains(&section) {
                    seen_sections.push(section);
                }
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind: LineKind::Section(section),
                    section: current_section,
                    hunk: None,
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            if raw_line.starts_with("diff --git ") {
                in_combined_hunk = false;
                in_binary_payload = false;
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind: LineKind::Meta,
                    section: current_section,
                    hunk: None,
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            if (raw_line.starts_with("Binary files ") && raw_line.ends_with(" differ"))
                || raw_line == "GIT binary patch"
            {
                binary = true;
                in_combined_hunk = false;
                if raw_line == "GIT binary patch" {
                    in_binary_payload = true;
                }
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind: LineKind::BinaryNotice,
                    section: current_section,
                    hunk: None,
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            if in_binary_payload {
                let kind = if raw_line.is_empty() {
                    in_binary_payload = false;
                    LineKind::Meta
                } else {
                    LineKind::BinaryNotice
                };
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind,
                    section: current_section,
                    hunk: None,
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            if let Some(header) = parse_hunk_header(raw_line) {
                hunk_id += 1;
                in_combined_hunk = false;
                active_hunk = Some(HunkTracker {
                    id: hunk_id,
                    old_line: header.old_start,
                    new_line: header.new_start,
                    old_remaining: header.old_count,
                    new_remaining: header.new_count,
                });
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind: LineKind::HunkHeader,
                    section: current_section,
                    hunk: Some(hunk_id),
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            if raw_line.starts_with("@@@") {
                hunk_id += 1;
                in_combined_hunk = true;
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind: LineKind::HunkHeader,
                    section: current_section,
                    hunk: Some(hunk_id),
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            if raw_line.starts_with("+++") || raw_line.starts_with("---") {
                in_combined_hunk = false;
                lines.push(PatchLine {
                    text: raw_line.to_owned(),
                    kind: LineKind::Meta,
                    section: current_section,
                    hunk: None,
                    old_line: None,
                    new_line: None,
                });
                continue;
            }

            let kind = match raw_line.as_bytes().first() {
                Some(b'+') => LineKind::Add,
                Some(b'-') => LineKind::Remove,
                Some(b' ') if in_combined_hunk => LineKind::Context,
                _ => {
                    if raw_line.is_empty() || raw_line == "Patch truncated." {
                        in_combined_hunk = false;
                    }
                    LineKind::Meta
                }
            };
            lines.push(PatchLine {
                text: raw_line.to_owned(),
                kind,
                section: current_section,
                hunk: in_combined_hunk.then_some(hunk_id),
                old_line: None,
                new_line: None,
            });
        }

        let cursor = lines
            .iter()
            .position(|line| matches!(line.kind, LineKind::Add | LineKind::Remove))
            .or_else(|| lines.iter().position(|line| line.kind.is_quotable()))
            .unwrap_or(0);

        Self {
            lines,
            binary,
            multi_section: seen_sections.len() > 1,
            max_line_num,
            cursor,
            anchor: None,
            scroll: 0,
            col: 0,
            search_matches: Vec::new(),
        }
    }

    fn selected_range(&self) -> Option<(usize, usize)> {
        if self.lines.is_empty() {
            return None;
        }
        let cursor = self.cursor.min(self.lines.len() - 1);
        match self.anchor {
            Some(anchor) => {
                let anchor = anchor.min(self.lines.len() - 1);
                Some((anchor.min(cursor), anchor.max(cursor)))
            }
            None => Some((cursor, cursor)),
        }
    }

    fn ensure_visible(&mut self, page_height: u16) {
        let visible = usize::from(page_height.max(1));
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + visible {
            self.scroll = self.cursor + 1 - visible;
        }
    }

    fn move_cursor(&mut self, delta: isize, page_height: u16, extend_selection: bool) {
        if self.lines.is_empty() {
            return;
        }
        if extend_selection && self.anchor.is_none() {
            self.anchor = Some(self.cursor);
        }
        let max_idx = self.lines.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(delta).min(max_idx);
        self.ensure_visible(page_height);
    }

    fn set_search(&mut self, query: &str, page_height: u16) -> usize {
        self.search_matches.clear();
        if query.is_empty() {
            return 0;
        }
        let needle = fold_patch_search(query);
        self.search_matches = self
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                fold_patch_search(&line.text)
                    .contains(&needle)
                    .then_some(index)
            })
            .collect();
        if let Some(index) = self
            .search_matches
            .iter()
            .copied()
            .find(|index| *index >= self.cursor)
            .or_else(|| self.search_matches.first().copied())
        {
            self.anchor = None;
            self.cursor = index;
            self.ensure_visible(page_height);
        }
        self.search_matches.len()
    }

    fn move_search_match(&mut self, backwards: bool, page_height: u16) -> bool {
        if self.search_matches.is_empty() {
            return false;
        }
        let next = if backwards {
            self.search_matches
                .iter()
                .copied()
                .rev()
                .find(|index| *index < self.cursor)
                .unwrap_or_else(|| *self.search_matches.last().unwrap())
        } else {
            self.search_matches
                .iter()
                .copied()
                .find(|index| *index > self.cursor)
                .unwrap_or(self.search_matches[0])
        };
        self.anchor = None;
        self.cursor = next;
        self.ensure_visible(page_height);
        true
    }

    fn is_search_match(&self, index: usize) -> bool {
        self.search_matches.binary_search(&index).is_ok()
    }

    fn search_position(&self) -> Option<(usize, usize)> {
        self.search_matches
            .binary_search(&self.cursor)
            .ok()
            .map(|index| (index + 1, self.search_matches.len()))
    }

    fn toggle_selection(&mut self) {
        if self.lines.is_empty() {
            return;
        }
        if self.anchor.is_some() {
            self.anchor = None;
        } else {
            self.anchor = Some(self.cursor);
        }
    }

    fn clear_selection(&mut self) -> bool {
        self.anchor.take().is_some()
    }
}

fn parse_hunk_header(line: &str) -> Option<HunkHeader> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let mut parts = ranges.split_whitespace();
    let old_part = parts.next()?.strip_prefix('-')?;
    let new_part = parts.next()?.strip_prefix('+')?;
    if parts.next().is_some() {
        return None;
    }
    let (old_start, old_count) = parse_hunk_range(old_part)?;
    let (new_start, new_count) = parse_hunk_range(new_part)?;
    Some(HunkHeader {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

fn parse_hunk_range(spec: &str) -> Option<(usize, usize)> {
    match spec.split_once(',') {
        Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
        None => Some((spec.parse().ok()?, 1)),
    }
}

fn format_line_range(min: usize, max: usize) -> String {
    if min == max {
        format!("L{min}")
    } else {
        format!("L{min}-L{max}")
    }
}

fn code_fence_for(lines: &[&str]) -> String {
    let mut max_run = 0usize;
    for line in lines {
        let mut run = 0usize;
        for ch in line.chars() {
            if ch == '`' {
                run += 1;
                max_run = max_run.max(run);
            } else {
                run = 0;
            }
        }
    }
    "`".repeat((max_run + 1).max(3))
}

fn build_quote(display_file: &str, patch: &PatchView) -> Result<Quote, String> {
    let Some((start, end)) = patch.selected_range() else {
        return Err("No diff lines available to quote.".into());
    };
    let selected = &patch.lines[start..=end];
    if selected
        .iter()
        .any(|line| line.kind == LineKind::BinaryNotice)
        || (patch.binary && !selected.iter().any(|line| line.kind.is_quotable()))
    {
        return Err(
            "Cannot quote lines from a binary file; press a to attach the file instead.".into(),
        );
    }

    let first_quotable = selected.iter().position(|line| line.kind.is_quotable());
    let last_quotable = selected.iter().rposition(|line| line.kind.is_quotable());
    let (Some(first_q), Some(mut last_q)) = (first_quotable, last_quotable) else {
        return Err("Select one or more diff lines to quote.".into());
    };
    if selected
        .get(last_q + 1)
        .is_some_and(|line| line.kind == LineKind::NoNewline)
    {
        last_q += 1;
    }
    let trimmed = &selected[first_q..=last_q];

    let mut sections = Vec::new();
    let mut hunks = Vec::new();
    let mut any_unlabeled = false;
    let mut has_remove = false;
    let mut has_new = false;
    let mut min_old: Option<usize> = None;
    let mut max_old: Option<usize> = None;
    let mut min_new: Option<usize> = None;
    let mut max_new: Option<usize> = None;

    for line in trimmed {
        if !line.kind.is_quotable() {
            continue;
        }
        if let Some(sec) = line.section
            && !sections.contains(&sec)
        {
            sections.push(sec);
        }
        if !hunks.contains(&line.hunk) {
            hunks.push(line.hunk);
        }
        if line.old_line.is_none() && line.new_line.is_none() {
            any_unlabeled = true;
        }
        if line.kind == LineKind::Remove {
            has_remove = true;
        }
        if matches!(line.kind, LineKind::Add | LineKind::Context) {
            has_new = true;
        }
        if let Some(old) = line.old_line {
            min_old = Some(min_old.map_or(old, |cur| cur.min(old)));
            max_old = Some(max_old.map_or(old, |cur| cur.max(old)));
        }
        if let Some(new) = line.new_line {
            min_new = Some(min_new.map_or(new, |cur| cur.min(new)));
            max_new = Some(max_new.map_or(new, |cur| cur.max(new)));
        }
    }

    let multiple_sections = sections.len() > 1;
    let multiple_hunks =
        hunks.len() > 1 || trimmed.iter().any(|line| line.kind == LineKind::HunkHeader);

    let emitted: Vec<&str> = trimmed
        .iter()
        .filter(|line| {
            if multiple_hunks || multiple_sections {
                line.kind.is_quotable()
                    || matches!(
                        line.kind,
                        LineKind::NoNewline | LineKind::HunkHeader | LineKind::Section(_)
                    )
            } else {
                line.kind.is_quotable() || line.kind == LineKind::NoNewline
            }
        })
        .map(|line| line.text.as_str())
        .collect();

    if emitted.len() > MAX_QUOTE_LINES {
        return Err(format!(
            "Selection exceeds {MAX_QUOTE_LINES} lines; select a smaller range or press a to attach the file."
        ));
    }

    let section_tag = if patch.multi_section && sections.len() == 1 {
        format!(" [{}]", sections[0].label())
    } else {
        String::new()
    };

    let label = if multiple_sections {
        format!("{display_file} (multiple diff sections)")
    } else if multiple_hunks {
        format!("{display_file}{section_tag} (multiple hunks)")
    } else if any_unlabeled {
        format!("{display_file}{section_tag} (line numbers unavailable)")
    } else {
        match (has_remove, has_new, min_old, max_old, min_new, max_new) {
            (false, true, _, _, Some(nmin), Some(nmax)) => {
                format!(
                    "{display_file}{section_tag}:{}",
                    format_line_range(nmin, nmax)
                )
            }
            (true, false, Some(omin), Some(omax), _, _) => {
                format!(
                    "{display_file}{section_tag} (old {})",
                    format_line_range(omin, omax)
                )
            }
            (true, true, Some(omin), Some(omax), Some(nmin), Some(nmax)) => {
                format!(
                    "{display_file}{section_tag}:{} (old {})",
                    format_line_range(nmin, nmax),
                    format_line_range(omin, omax)
                )
            }
            _ => format!("{display_file}{section_tag} (line numbers unavailable)"),
        }
    };

    let fence = code_fence_for(&emitted);
    let body = emitted.join("\n");
    let block = format!("`{label}`\n{fence}diff\n{body}\n{fence}");
    Ok(Quote { label, block })
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("review.open", "Git changes: review the active workspace"),
        ("review.refresh", "Git changes: refresh"),
        ("review.patch", "Git changes: open the selected patch"),
        (
            "review.attach",
            "Git changes: attach the selected file to the draft",
        ),
        (
            "review.select",
            "Git changes: toggle line range selection in the patch",
        ),
        ("review.selectUp", "Git changes: extend selection up"),
        ("review.selectDown", "Git changes: extend selection down"),
        (
            "review.quote",
            "Git changes: quote selected diff lines to the draft",
        ),
        ("review.search", "Git changes: find text in the patch"),
        ("review.searchNext", "Git changes: next patch search match"),
        (
            "review.searchPrevious",
            "Git changes: previous patch search match",
        ),
        (
            "review.toggleSource",
            "Git changes: switch between Git and session diffs",
        ),
        ("review.stage", "Git changes: stage the selected file"),
        ("review.unstage", "Git changes: unstage the selected file"),
        ("review.discard", "Git changes: discard unstaged changes"),
        (
            "review.edit",
            "Git changes: open the selected file in editor",
        ),
        ("review.back", "Git changes: go back"),
        ("review.up", "Git changes: previous row"),
        ("review.down", "Git changes: next row"),
        ("review.pageUp", "Git changes: previous page"),
        ("review.pageDown", "Git changes: next page"),
        ("review.left", "Git changes: scroll left"),
        ("review.right", "Git changes: scroll right"),
    ]
    .into_iter()
    .map(|(id, title)| {
        let spec = CommandSpec::new(id, title);
        if id == "review.open" {
            spec
        } else {
            spec.hidden()
        }
    })
    .collect()
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

fn dispatch(id: &str) -> Vec<Action> {
    vec![Action::Command(Command::new(id))]
}

fn selected_path(open: &Review, cx: &UpdateCx) -> Option<PathBuf> {
    match open.source {
        Source::Git => open
            .files
            .get(open.selected)
            .map(|file| open.cwd.join(&file.path)),
        Source::Session => cx
            .model
            .active_transcript()
            .and_then(|t| t.diffs().get(open.selected).map(|d| open.cwd.join(&d.path))),
    }
}

fn selected_display_path(open: &Review, cx: &UpdateCx) -> Option<String> {
    match open.source {
        Source::Git => open
            .files
            .get(open.selected)
            .map(|file| display_path(&file.path)),
        Source::Session => cx
            .model
            .active_transcript()
            .and_then(|t| t.diffs().get(open.selected).map(|d| display_path(&d.path))),
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) if command.id == "review.open" => {
            let Some(cwd) = cx.model.active_session().map(|session| session.cwd.clone()) else {
                return vec![Action::Notify(hl_core::Notice {
                    level: hl_core::NoticeLevel::Info,
                    text: "Open a session to review its Git changes.".into(),
                })];
            };
            state.open = Some(Review {
                cwd,
                source: Source::Git,
                files: Vec::new(),
                selected: 0,
                page: Page::Files,
                pending: false,
                error: None,
                search: None,
            });
            return dispatch("review.refresh");
        }
        Msg::Key(key) => {
            let shift = key.modifiers.contains(KeyModifiers::SHIFT);
            let id = match key.code {
                KeyCode::Esc => "review.back",
                KeyCode::Enter => "review.patch",
                KeyCode::Tab => "review.toggleSource",
                KeyCode::Char('r') => "review.refresh",
                KeyCode::Char('s') => "review.stage",
                KeyCode::Char('u') => "review.unstage",
                KeyCode::Char('d') => "review.discard",
                KeyCode::Char('e') => "review.edit",
                KeyCode::Char('a') => "review.attach",
                KeyCode::Char('v' | ' ') => "review.select",
                KeyCode::Char('q') => "review.quote",
                KeyCode::Char('/') => "review.search",
                KeyCode::Char('f') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    "review.search"
                }
                KeyCode::Char('n') if shift => "review.searchPrevious",
                KeyCode::Char('N') => "review.searchPrevious",
                KeyCode::Char('n') => "review.searchNext",
                KeyCode::Char('c') => return dispatch("git.commit"),
                KeyCode::Char('P') => return dispatch("git.push"),
                KeyCode::Char('p') => return dispatch("git.pr"),
                KeyCode::Up if shift => "review.selectUp",
                KeyCode::Down if shift => "review.selectDown",
                KeyCode::Up => "review.up",
                KeyCode::Down => "review.down",
                KeyCode::PageUp => "review.pageUp",
                KeyCode::PageDown => "review.pageDown",
                KeyCode::Left => "review.left",
                KeyCode::Right => "review.right",
                _ => return Vec::new(),
            };
            return dispatch(id);
        }
        Msg::Mouse(mouse) => {
            let id = match mouse.kind {
                MouseEventKind::ScrollUp => "review.up",
                MouseEventKind::ScrollDown => "review.down",
                _ => return Vec::new(),
            };
            return dispatch(id);
        }
        _ => {}
    }

    if let Msg::Picked { tag, value } = &msg {
        if tag != "search" {
            return Vec::new();
        }
        let Some(open) = &mut state.open else {
            return Vec::new();
        };
        open.search = (!value.is_empty()).then_some(value.clone());
        let Page::Patch(patch) = &mut open.page else {
            return Vec::new();
        };
        let count = patch.set_search(value, review_body(cx.layout.area).height);
        if value.is_empty() || count > 0 {
            return Vec::new();
        }
        return vec![Action::Notify(hl_core::Notice {
            level: hl_core::NoticeLevel::Warning,
            text: format!("No diff lines match “{value}”."),
        })];
    }

    let Some(open) = &mut state.open else {
        return Vec::new();
    };
    let query = match msg {
        Msg::Loaded(id, reply) if id == state.generation => {
            open.pending = false;
            match reply {
                Ok(Reply::Status { root, mut files }) => {
                    let selected = open.files.get(open.selected).map(|file| &file.path);
                    sort_review_files(&mut files);
                    let found =
                        selected.and_then(|path| files.iter().position(|file| &file.path == path));
                    open.selected = found.unwrap_or(0);
                    if found.is_none() && matches!(open.page, Page::Patch(_)) {
                        open.page = Page::Files;
                    }
                    open.cwd = root;
                    open.files = files;
                }
                Ok(Reply::Patch(text)) => {
                    let mut patch = PatchView::parse(&text);
                    let height = review_body(cx.layout.area).height;
                    if let Some(query) = &open.search {
                        patch.set_search(query, height);
                    }
                    patch.ensure_visible(height);
                    open.page = Page::Patch(patch);
                }
                Err(error) => open.error = Some(error),
            }
            return Vec::new();
        }
        Msg::Command(command) => match command.id.as_str() {
            "review.search" => {
                if !matches!(open.page, Page::Patch(_)) {
                    return vec![Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Info,
                        text: "Open a diff before searching it.".into(),
                    })];
                }
                return vec![Action::OpenPicker(crate::picker::Spec {
                    title: "Find in diff".into(),
                    kind: crate::picker::Kind::LiteralInput {
                        initial: open.search.clone().unwrap_or_default(),
                    },
                    purpose: crate::picker::Purpose::Module {
                        owner: "review",
                        tag: "search".into(),
                    },
                })];
            }
            "review.searchNext" | "review.searchPrevious" => {
                let backwards = command.id == "review.searchPrevious";
                let found = match &mut open.page {
                    Page::Patch(patch) => {
                        patch.move_search_match(backwards, review_body(cx.layout.area).height)
                    }
                    Page::Files => false,
                };
                return if found {
                    Vec::new()
                } else {
                    vec![Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Info,
                        text: "No active diff search matches.".into(),
                    })]
                };
            }
            "review.toggleSource" => {
                open.source = match open.source {
                    Source::Git => Source::Session,
                    Source::Session => Source::Git,
                };
                open.selected = 0;
                open.page = Page::Files;
                open.error = None;
                if open.source == Source::Git {
                    Query::Status
                } else {
                    open.pending = false;
                    return Vec::new();
                }
            }
            "review.refresh" => match open.source {
                Source::Git => match &open.page {
                    Page::Files => Query::Status,
                    Page::Patch(_) => {
                        let Some(file) = open.files.get(open.selected) else {
                            return Vec::new();
                        };
                        Query::Patch(file.clone())
                    }
                },
                Source::Session => return Vec::new(),
            },
            "review.patch" if !open.pending && matches!(open.page, Page::Files) => {
                match open.source {
                    Source::Git => {
                        let Some(file) = open.files.get(open.selected) else {
                            return Vec::new();
                        };
                        Query::Patch(file.clone())
                    }
                    Source::Session => {
                        let diffs = cx
                            .model
                            .active_transcript()
                            .map(crate::transcript::Transcript::diffs)
                            .unwrap_or_default();
                        let Some(diff) = diffs.get(open.selected) else {
                            return Vec::new();
                        };
                        let text = similar::TextDiff::from_lines(
                            diff.old_text.as_deref().unwrap_or_default(),
                            &diff.new_text,
                        )
                        .unified_diff()
                        .header(
                            &format!("a/{}", diff.path.display()),
                            &format!("b/{}", diff.path.display()),
                        )
                        .to_string();
                        let mut patch = PatchView::parse(&text);
                        let height = review_body(cx.layout.area).height;
                        if let Some(query) = &open.search {
                            patch.set_search(query, height);
                        }
                        patch.ensure_visible(height);
                        open.page = Page::Patch(patch);
                        return Vec::new();
                    }
                }
            }
            "review.stage" if open.source == Source::Git && !open.pending => {
                let Some(file) = open.files.get(open.selected) else {
                    return Vec::new();
                };
                Query::Stage(file.path.clone())
            }
            "review.unstage" if open.source == Source::Git && !open.pending => {
                let Some(file) = open.files.get(open.selected) else {
                    return Vec::new();
                };
                Query::Unstage(file.path.clone())
            }
            "review.discard" if open.source == Source::Git && !open.pending => {
                let Some(file) = open.files.get(open.selected) else {
                    return Vec::new();
                };
                Query::Discard(file.path.clone())
            }
            "review.attach" => {
                return selected_path(open, cx)
                    .map(|path| {
                        vec![
                            Action::Composer(crate::composer::Msg::Attach(
                                hl_core::Attachment::File(path.clone()),
                            )),
                            Action::Notify(hl_core::Notice {
                                level: hl_core::NoticeLevel::Success,
                                text: format!("Attached {} to the draft.", display_path(&path)),
                            }),
                        ]
                    })
                    .unwrap_or_default();
            }
            "review.edit" => {
                return selected_path(open, cx)
                    .map(|path| Action::Effect(Effect::OpenInEditor(path)))
                    .into_iter()
                    .collect();
            }
            "review.select" => {
                if let Page::Patch(patch) = &mut open.page {
                    patch.toggle_selection();
                }
                return Vec::new();
            }
            "review.quote" => {
                let Some(display_file) = selected_display_path(open, cx) else {
                    return Vec::new();
                };
                let Page::Patch(patch) = &mut open.page else {
                    return Vec::new();
                };
                return match build_quote(&display_file, patch) {
                    Ok(quote) => {
                        patch.clear_selection();
                        vec![
                            Action::Composer(crate::composer::Msg::AppendQuote(quote.block)),
                            Action::Notify(hl_core::Notice {
                                level: hl_core::NoticeLevel::Success,
                                text: format!("Quoted {} to the draft.", quote.label),
                            }),
                        ]
                    }
                    Err(reason) => vec![Action::Notify(hl_core::Notice {
                        level: hl_core::NoticeLevel::Warning,
                        text: reason,
                    })],
                };
            }
            "review.back" => {
                if let Page::Patch(patch) = &mut open.page
                    && patch.clear_selection()
                {
                    return Vec::new();
                }
                state.generation += 1;
                if matches!(open.page, Page::Files) {
                    state.open = None;
                } else {
                    open.page = Page::Files;
                    open.pending = false;
                    open.error = None;
                }
                return Vec::new();
            }
            id => {
                let session_count = cx.model.active_transcript().map_or(0, |t| t.diffs().len());
                scroll(open, id, review_body(cx.layout.area).height, session_count);
                return Vec::new();
            }
        },
        _ => return Vec::new(),
    };
    open.error = None;
    open.pending = true;
    state.generation += 1;
    vec![Action::Effect(Effect::Review(Request {
        id: state.generation,
        cwd: open.cwd.clone(),
        query,
    }))]
}

fn scroll(open: &mut Review, id: &str, page_height: u16, session_count: usize) {
    let page_height = page_height.max(1);
    let delta = match id {
        "review.up" | "review.selectUp" => -1,
        "review.down" | "review.selectDown" => 1,
        "review.pageUp" => -(page_height as isize),
        "review.pageDown" => page_height as isize,
        _ => 0,
    };
    let extend_selection = matches!(id, "review.selectUp" | "review.selectDown");
    match &mut open.page {
        Page::Files => {
            if !open.pending {
                let len = match open.source {
                    Source::Git => open.files.len(),
                    Source::Session => session_count,
                };
                open.selected = open
                    .selected
                    .saturating_add_signed(delta)
                    .min(len.saturating_sub(1));
            }
        }
        Page::Patch(patch) => {
            if delta != 0 {
                patch.move_cursor(delta, page_height, extend_selection);
            }
            patch.col = match id {
                "review.left" => patch.col.saturating_sub(8),
                "review.right" => patch.col.saturating_add(8),
                _ => patch.col,
            };
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(open) = &state.open else {
        return;
    };
    let session_diffs = cx
        .model
        .active_transcript()
        .map(crate::transcript::Transcript::diffs)
        .unwrap_or_default();
    let title = match (&open.source, &open.page) {
        (Source::Git, Page::Files) => "Git changes [Working tree]".to_owned(),
        (Source::Session, Page::Files) => format!("Session diffs ({} files)", session_diffs.len()),
        (Source::Git, Page::Patch(_)) => format!(
            "Git changes · {}",
            open.files
                .get(open.selected)
                .map_or_else(String::new, |f| display_path(&f.path))
        ),
        (Source::Session, Page::Patch(_)) => format!(
            "Session diff · {}",
            session_diffs
                .get(open.selected)
                .map_or_else(String::new, |d| display_path(&d.path))
        ),
    };
    let Some(inner) = ui::panel(area, buf, &title, cx.theme) else {
        return;
    };
    let body = review_body(area);
    let notice = match open.source {
        Source::Git => {
            if open.pending {
                Some(("Reading Git…", Role::TextMuted))
            } else if let Some(error) = &open.error {
                Some((error.as_str(), Role::Error))
            } else if open.files.is_empty() {
                Some(("Working tree is clean.", Role::TextMuted))
            } else {
                None
            }
        }
        Source::Session => {
            if session_diffs.is_empty() {
                Some((
                    "No file diffs recorded in this session yet.",
                    Role::TextMuted,
                ))
            } else {
                None
            }
        }
    };
    if let Some((text, role)) = notice {
        Paragraph::new(text)
            .style(cx.theme.fg(role))
            .wrap(ratatui::widgets::Wrap { trim: true })
            .render(body, buf);
    } else {
        match &open.page {
            Page::Files => match open.source {
                Source::Git => {
                    let first = open
                        .selected
                        .saturating_sub(usize::from(body.height.saturating_sub(1)));
                    for (index, (y, file)) in (body.y..body.bottom())
                        .zip(open.files.iter().skip(first))
                        .enumerate()
                    {
                        let style = if first + index == open.selected {
                            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                        } else {
                            cx.theme.fg(Role::Text)
                        };
                        let path = display_path(&file.path);
                        let path = file.previous.as_ref().map_or(path.clone(), |old| {
                            format!("{} → {path}", display_path(old))
                        });
                        let [staged, unstaged] = file
                            .status
                            .map(|code| if code == b' ' { '·' } else { char::from(code) });
                        buf.set_style(Rect::new(body.x, y, body.width, 1), style);
                        buf.set_stringn(
                            body.x,
                            y,
                            format!("{staged}{unstaged}  {path}"),
                            usize::from(body.width),
                            style,
                        );
                    }
                }
                Source::Session => {
                    let selected = open.selected.min(session_diffs.len().saturating_sub(1));
                    let first = selected.saturating_sub(usize::from(body.height.saturating_sub(1)));
                    for (index, (y, diff)) in (body.y..body.bottom())
                        .zip(session_diffs.iter().skip(first))
                        .enumerate()
                    {
                        let style = if first + index == selected {
                            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
                        } else {
                            cx.theme.fg(Role::Text)
                        };
                        buf.set_style(Rect::new(body.x, y, body.width, 1), style);
                        buf.set_stringn(
                            body.x,
                            y,
                            format!("±  {}", display_path(&diff.path)),
                            usize::from(body.width),
                            style,
                        );
                    }
                }
            },
            Page::Patch(patch) => render_patch(patch, body, cx, buf),
        }
    }
    let help = match (&open.source, &open.page) {
        (Source::Git, Page::Files) => {
            "Enter diff · a attach · s stage · u unstage · d discard · c commit · P push · p PR · e edit · Tab session diffs · Esc close".to_owned()
        }
        (Source::Session, Page::Files) => {
            "Enter diff · a attach · e edit · Tab Git changes · Esc close".to_owned()
        }
        (_, Page::Patch(patch)) => {
            if patch.anchor.is_some()
                && let Some((start, end)) = patch.selected_range()
            {
                let count = end - start + 1;
                let unit = if count == 1 { "line" } else { "lines" };
                format!(
                    "Arrows extend · q quote ({count} {unit}) · v/Esc cancel selection"
                )
            } else if let Some(query) = open.search.as_deref() {
                let status = match patch.search_position() {
                    Some((current, total)) => format!("{current}/{total}"),
                    None if patch.search_matches.is_empty() => "no matches".to_owned(),
                    None => format!("{} matches", patch.search_matches.len()),
                };
                format!(
                    "/ “{query}” {status} · n/N match · v select · q quote · r refresh · Esc files"
                )
            } else {
                "Arrows move · / find · n/N match · v/Space select · q quote · a attach · r refresh · Esc files"
                    .to_owned()
            }
        }
    };
    buf.set_stringn(
        inner.x,
        inner.bottom() - 1,
        &help,
        usize::from(inner.width),
        cx.theme.fg(Role::TextMuted),
    );
}

fn render_patch(patch: &PatchView, body: Rect, cx: &ViewCx, buf: &mut Buffer) {
    if patch.lines.is_empty() || body.width == 0 || body.height == 0 {
        return;
    }
    let selection = patch.selected_range();
    let show_numbers = patch.max_line_num > 0;
    let digits = if show_numbers {
        patch.max_line_num.to_string().len().max(2)
    } else {
        0
    };
    let mut gutter_width = if show_numbers { digits * 2 + 4 } else { 2 };
    if usize::from(body.width) <= gutter_width + 4 {
        gutter_width = 0;
    }
    let selected_style = cx.theme.pair(Role::SelectionFg, Role::SelectionBg);
    let muted_style = cx.theme.fg(Role::TextMuted);

    for (row_offset, (idx, line)) in patch
        .lines
        .iter()
        .enumerate()
        .skip(patch.scroll)
        .take(usize::from(body.height))
        .enumerate()
    {
        let y = body.y + row_offset as u16;
        let is_cursor = idx == patch.cursor;
        let is_selected = selection.is_some_and(|(start, end)| (start..=end).contains(&idx));
        let is_match = patch.is_search_match(idx);
        let marker = if is_cursor {
            '>'
        } else if is_selected {
            '│'
        } else {
            ' '
        };
        if is_selected {
            buf.set_style(Rect::new(body.x, y, body.width, 1), selected_style);
        }
        if gutter_width > 0 {
            let gutter = if show_numbers {
                let old = line
                    .old_line
                    .map_or_else(|| " ".repeat(digits), |n| format!("{n:>digits$}"));
                let new = line
                    .new_line
                    .map_or_else(|| " ".repeat(digits), |n| format!("{n:>digits$}"));
                format!("{old} {new} {marker} ")
            } else {
                format!("{marker} ")
            };
            let gutter_style = if is_selected {
                selected_style
            } else {
                muted_style
            };
            buf.set_stringn(body.x, y, gutter, gutter_width, gutter_style);
        }
        let text_x = body.x + gutter_width as u16;
        let text_width = body.width.saturating_sub(gutter_width as u16);
        let mut text_style = if is_selected {
            selected_style
        } else {
            let role = match line.kind {
                LineKind::Add => Role::DiffAdd,
                LineKind::Remove => Role::DiffRemove,
                LineKind::HunkHeader => Role::DiffHunk,
                LineKind::Meta
                | LineKind::NoNewline
                | LineKind::Section(_)
                | LineKind::BinaryNotice => Role::TextMuted,
                LineKind::Context => Role::Text,
            };
            cx.theme.fg(role)
        };
        if is_match {
            text_style = text_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        }
        let display: std::borrow::Cow<'_, str> = if line.text.contains('\t') {
            std::borrow::Cow::Owned(line.text.replace('\t', "    "))
        } else {
            std::borrow::Cow::Borrowed(line.text.as_str())
        };
        Paragraph::new(Line::styled(display.as_ref(), text_style))
            .scroll((0, patch.col))
            .render(Rect::new(text_x, y, text_width, 1), buf);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ChangeTier {
    Source,
    Test,
    Generated,
}

fn change_tier(path: &std::path::Path) -> ChangeTier {
    let segments: Vec<_> = path
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .collect();
    let name = segments.last().copied().unwrap_or_default();
    let generated_name = matches!(
        name,
        "pnpm-lock.yaml"
            | "yarn.lock"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "bun.lock"
            | "bun.lockb"
            | "deno.lock"
            | "Cargo.lock"
            | "go.sum"
            | "go.work.sum"
            | "gradle.lockfile"
            | "composer.lock"
            | "Gemfile.lock"
            | "packages.lock.json"
            | "Pipfile.lock"
            | "poetry.lock"
            | "pdm.lock"
            | "uv.lock"
            | "pixi.lock"
            | "flake.lock"
            | "Podfile.lock"
            | "MODULE.bazel.lock"
            | "Package.resolved"
            | "pubspec.lock"
            | "mix.lock"
            | ".terraform.lock.hcl"
    ) || name.ends_with(".snap")
        || name.ends_with(".min.js")
        || name.ends_with(".min.css")
        || name.contains(".generated.");
    if generated_name
        || segments[..segments.len().saturating_sub(1)]
            .iter()
            .any(|segment| {
                matches!(
                    *segment,
                    "__snapshots__" | "__generated__" | "dist" | "build" | "vendor"
                )
            })
    {
        return ChangeTier::Generated;
    }
    if name.contains(".test.")
        || name.contains(".spec.")
        || name.ends_with("_test.go")
        || name == "tests.rs"
        || name.ends_with("_test.rs")
        || name.ends_with("_tests.rs")
        || segments[..segments.len().saturating_sub(1)]
            .iter()
            .any(|segment| matches!(*segment, "__tests__" | "tests" | "test"))
    {
        return ChangeTier::Test;
    }
    ChangeTier::Source
}

fn source_base_name(path: &std::path::Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.rsplit_once('.') {
        Some((base, extension)) if !base.is_empty() && !extension.is_empty() => base.to_owned(),
        _ => name,
    }
}

fn tested_source_candidates(path: &std::path::Path) -> Vec<String> {
    let mut name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut preserve_dotted_stem = false;
    for marker in [".test.", ".spec."] {
        if let Some((base, _)) = name.split_once(marker) {
            name = base.to_owned();
            preserve_dotted_stem = true;
            break;
        }
    }
    for suffix in ["_test.go", "_test.rs", "_tests.rs"] {
        if let Some(base) = name.strip_suffix(suffix) {
            name = base.to_owned();
            preserve_dotted_stem = true;
            break;
        }
    }
    if !preserve_dotted_stem {
        name = source_base_name(std::path::Path::new(&name));
    }
    let mut candidates = vec![name.clone()];
    while let Some((base, _)) = name.rsplit_once('.') {
        if base.is_empty() {
            break;
        }
        name = base.to_owned();
        candidates.push(name.clone());
    }
    candidates
}

fn sort_review_files(files: &mut [Change]) {
    let mut source_positions = std::collections::HashMap::new();
    for (index, file) in files.iter().enumerate() {
        if change_tier(&file.path) == ChangeTier::Source {
            source_positions
                .entry(source_base_name(&file.path))
                .or_insert(index);
        }
    }
    let tested_position = |path: &std::path::Path| {
        tested_source_candidates(path)
            .iter()
            .find_map(|name| source_positions.get(name))
            .copied()
            .unwrap_or(usize::MAX)
    };
    files.sort_by(|left, right| {
        let left_tier = change_tier(&left.path);
        let right_tier = change_tier(&right.path);
        left_tier
            .cmp(&right_tier)
            .then_with(|| {
                if left_tier == ChangeTier::Test {
                    tested_position(&left.path)
                        .cmp(&tested_position(&right.path))
                        .then_with(|| left.path.cmp(&right.path))
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .then_with(|| {
                if left_tier == ChangeTier::Generated {
                    left.path.cmp(&right.path)
                } else {
                    std::cmp::Ordering::Equal
                }
            })
    });
}

fn display_path(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::update;
    use crate::testing::{booted, press, render, type_text};
    use std::path::PathBuf;

    fn open_review() -> (crate::app::AppState, Request) {
        let mut app = booted(100, 30);
        let effects = update(&mut app, Action::Command(Command::new("review.open")));
        let request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(request) => Some(request),
                _ => None,
            })
            .expect("opening review requests Git status");
        assert!(matches!(request.query, Query::Status));
        (app, request)
    }

    fn load_files(app: &mut crate::app::AppState, id: u64) -> Vec<Change> {
        let mut files = vec![
            Change {
                status: *b"M ",
                path: PathBuf::from("src/main.rs"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("crates/tui/src/review.rs"),
                previous: None,
            },
        ];
        sort_review_files(&mut files);
        update(
            app,
            Action::Review(Msg::Loaded(
                id,
                Ok(Reply::Status {
                    root: PathBuf::from("/repo"),
                    files: files.clone(),
                }),
            )),
        );
        files
    }

    #[test]
    fn review_files_order_sources_before_tests_and_generated_files() {
        let change = |path: &str| Change {
            status: *b" M",
            path: PathBuf::from(path),
            previous: None,
        };
        let mut files = vec![
            change("Cargo.lock"),
            change("crates/tui/tests/review.rs"),
            change("assets/bundle.min.js"),
            change("src/main.rs"),
            change("vendor/generated/lib.rs"),
            change("crates/tui/src/review.spec.rs"),
            change("codec_test.go"),
            change("crates/tui/src/architecture_tests.rs"),
            change("crates/tui/src/tests.rs"),
            change("crates/tui/src/review.rs"),
        ];
        sort_review_files(&mut files);
        let paths: Vec<_> = files
            .iter()
            .map(|file| file.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            paths,
            [
                "src/main.rs",
                "crates/tui/src/review.rs",
                "crates/tui/src/review.spec.rs",
                "crates/tui/tests/review.rs",
                "codec_test.go",
                "crates/tui/src/architecture_tests.rs",
                "crates/tui/src/tests.rs",
                "Cargo.lock",
                "assets/bundle.min.js",
                "vendor/generated/lib.rs",
            ]
        );
    }

    #[test]
    fn tests_order_near_their_matching_source_before_unmatched_tests() {
        let change = |path: &str| Change {
            status: *b" M",
            path: PathBuf::from(path),
            previous: None,
        };
        let mut files = vec![
            change("src/unmatched.test.ts"),
            change("src/a.browser.test.ts"),
            change("src/a.ts"),
            change("src/z.ts"),
            change("src/z.test.ts"),
        ];
        sort_review_files(&mut files);
        let paths: Vec<_> = files
            .iter()
            .map(|file| file.path.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            paths,
            [
                "src/a.ts",
                "src/z.ts",
                "src/a.browser.test.ts",
                "src/z.test.ts",
                "src/unmatched.test.ts",
            ]
        );
    }

    #[test]
    fn module_bazel_pixi_and_go_work_lockfiles_are_generated() {
        for path in [
            "MODULE.bazel.lock",
            "pixi.lock",
            "go.work.sum",
            ".terraform.lock.hcl",
        ] {
            assert_eq!(
                change_tier(std::path::Path::new(path)),
                ChangeTier::Generated
            );
        }
    }

    #[test]
    fn opening_review_requests_git_status_and_lists_files() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        let screen = render(&app);
        assert!(screen.contains("Git changes [Working tree]"));
        assert!(screen.contains("src/main.rs"));
        assert!(screen.contains("crates/tui/src/review.rs"));
    }

    #[test]
    fn enter_requests_the_selected_patch_and_escape_closes_review() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        let effects = press(&mut app, "enter");
        let patch_request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(request) => Some(request),
                _ => None,
            })
            .expect("enter requests the selected patch");
        assert_eq!(patch_request.query, Query::Patch(files[0].clone()));

        update(
            &mut app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(
                    "diff --git a/src/main.rs b/src/main.rs\n+fn main() {}\n".into(),
                )),
            )),
        );
        assert!(render(&app).contains("+fn main() {}"));
        press(&mut app, "esc");
        press(&mut app, "esc");
        assert!(!render(&app).contains("Git changes [Working tree]"));
    }

    #[test]
    fn attach_adds_the_selected_file_to_the_draft() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        press(&mut app, "a");
        press(&mut app, "esc");
        assert_eq!(
            press(&mut app, "enter"),
            vec![Effect::Engine(hl_core::EngineCommand::Prompt {
                session: app.model.active.unwrap(),
                text: String::new(),
                attachments: vec![hl_core::Attachment::File(PathBuf::from(
                    "/repo/src/main.rs"
                ))],
            })]
        );
    }

    #[test]
    fn stage_unstage_and_discard_target_the_selected_file() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        for (key, expected) in [
            ("s", Query::Stage(files[0].path.clone())),
            ("u", Query::Unstage(files[0].path.clone())),
            ("d", Query::Discard(files[0].path.clone())),
        ] {
            let effects = press(&mut app, key);
            let request = effects
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Review(request) => Some(request),
                    _ => None,
                })
                .expect("file action requests a Git mutation");
            assert_eq!(request.query, expected);
            update(
                &mut app,
                Action::Review(Msg::Loaded(
                    request.id,
                    Ok(Reply::Status {
                        root: PathBuf::from("/repo"),
                        files: files.clone(),
                    }),
                )),
            );
        }
    }

    fn open_patch(app: &mut crate::app::AppState, patch_text: &str) {
        let effects = press(app, "enter");
        let patch_request = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(request) => Some(request),
                _ => None,
            })
            .expect("enter requests the selected patch");
        update(
            app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(patch_text.to_owned())),
            )),
        );
    }

    fn open_patch_fixture(patch_text: &str) -> crate::app::AppState {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        open_patch(&mut app, patch_text);
        app
    }

    fn patch_view(app: &crate::app::AppState) -> &PatchView {
        let review = app.review.open.as_ref().expect("review stays open");
        match &review.page {
            Page::Patch(patch) => patch,
            Page::Files => panic!("expected patch page"),
        }
    }

    #[test]
    fn slash_searches_patch_case_insensitively_and_n_navigates_with_wraparound() {
        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
@@ -1,4 +1,6 @@
+alpha one
 context
+Alpha two
 context
+alpha three
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        assert!(render(&app).contains("Find in diff"));
        type_text(&mut app, "alpha");
        press(&mut app, "enter");

        let first = patch_view(&app).cursor;
        assert_eq!(patch_view(&app).search_matches.len(), 3);
        assert!(patch_view(&app).lines[first].text.contains("alpha one"));
        assert!(render(&app).contains("1/3"));

        press(&mut app, "n");
        let second = patch_view(&app).cursor;
        assert!(patch_view(&app).lines[second].text.contains("Alpha two"));
        press(&mut app, "n");
        let third = patch_view(&app).cursor;
        assert!(patch_view(&app).lines[third].text.contains("alpha three"));
        press(&mut app, "n");
        assert_eq!(patch_view(&app).cursor, first);
        press(&mut app, "shift+n");
        assert_eq!(patch_view(&app).cursor, third);
    }

    #[test]
    fn diff_search_preserves_significant_spaces() {
        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
@@ -1 +1,3 @@
+    indented
+  two spaces
 context
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        type_text(&mut app, "    ");
        press(&mut app, "enter");
        assert_eq!(review_search(&app).as_deref(), Some("    "));
        assert_eq!(patch_view(&app).search_matches.len(), 1);

        press(&mut app, "/");
        press(&mut app, "ctrl+u");
        press(&mut app, "enter");
        assert_eq!(review_search(&app), None);
        assert!(patch_view(&app).search_matches.is_empty());
    }

    #[test]
    fn diff_search_folds_precomposed_and_decomposed_accents() {
        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
@@ -1 +1,3 @@
+// Save the café menu
+// Cre\u{301}er
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        type_text(&mut app, "cafe");
        press(&mut app, "enter");
        assert_eq!(patch_view(&app).search_matches.len(), 1);

        press(&mut app, "/");
        press(&mut app, "ctrl+u");
        type_text(&mut app, "creer");
        press(&mut app, "enter");
        assert_eq!(patch_view(&app).search_matches.len(), 1);
    }

    #[test]
    fn diff_search_does_not_equate_ascii_and_curly_quotes() {
        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
@@ -1 +1,2 @@
+// “hello”
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        type_text(&mut app, "\"");
        press(&mut app, "enter");
        assert!(patch_view(&app).search_matches.is_empty());
    }

    #[test]
    fn diff_search_does_not_fold_subscript_identifiers() {
        let patch_text = "\
diff --git a/math.rs b/math.rs
@@ -1 +1 @@
+let x\u{1d62} = 1;
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        type_text(&mut app, "xi");
        press(&mut app, "enter");
        assert!(patch_view(&app).search_matches.is_empty());
    }

    #[test]
    fn diff_search_matches_sigma_inside_greek_words() {
        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
@@ -1 +1,2 @@
+ΟΣΑ
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        type_text(&mut app, "ΟΣ");
        press(&mut app, "enter");
        assert_eq!(patch_view(&app).search_matches.len(), 1);
    }

    #[test]
    fn empty_diff_search_clears_matches_and_missing_text_reports_none() {
        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
@@ -1 +1,2 @@
 context
+needle
";
        let mut app = open_patch_fixture(patch_text);
        press(&mut app, "/");
        type_text(&mut app, "needle");
        press(&mut app, "enter");
        assert_eq!(patch_view(&app).search_matches.len(), 1);

        press(&mut app, "/");
        press(&mut app, "ctrl+u");
        type_text(&mut app, "missing");
        press(&mut app, "enter");
        assert!(patch_view(&app).search_matches.is_empty());
        let review = app.review.open.as_ref().expect("review stays open");
        assert_eq!(review.search.as_deref(), Some("missing"));

        press(&mut app, "/");
        press(&mut app, "ctrl+u");
        press(&mut app, "enter");
        assert!(patch_view(&app).search_matches.is_empty());
        assert_eq!(review_search(&app), None);
    }

    fn review_search(app: &crate::app::AppState) -> Option<String> {
        app.review
            .open
            .as_ref()
            .and_then(|review| review.search.clone())
    }

    #[test]
    fn parses_unified_diff_line_numbers_across_hunks_and_sections() {
        let patch_text = "\
Staged

diff --git a/src/main.rs b/src/main.rs
index 1111111..2222222 100644
--- a/src/main.rs
+++ b/src/main.rs
@@ -1 +1,2 @@
--- sql comment
+fn main() {
+    println!(\"hi\");
\\ No newline at end of file

Unstaged

diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -10,3 +10,3 @@ fn helper() {
 let a = 1;
-let b = 2;
+let b = 3;
 let c = 4;
";
        let patch = PatchView::parse(patch_text);
        assert!(patch.multi_section);
        assert!(!patch.binary);

        // First hunk: omitted old_count defaults to 1, "--- sql comment" inside hunk is Remove(old=1).
        let sql_remove = patch
            .lines
            .iter()
            .find(|l| l.text == "--- sql comment")
            .expect("removed line starting with ---");
        assert_eq!(sql_remove.kind, LineKind::Remove);
        assert_eq!(sql_remove.old_line, Some(1));
        assert_eq!(sql_remove.new_line, None);
        assert_eq!(sql_remove.section, Some(PatchSection::Staged));

        let added_hi = patch
            .lines
            .iter()
            .find(|l| l.text == "+    println!(\"hi\");")
            .expect("second added line");
        assert_eq!(added_hi.kind, LineKind::Add);
        assert_eq!(added_hi.old_line, None);
        assert_eq!(added_hi.new_line, Some(2));
        assert_eq!(added_hi.section, Some(PatchSection::Staged));

        // Second section hunk: context/remove/add/context line numbers.
        let ctx_a = patch
            .lines
            .iter()
            .find(|l| l.text == " let a = 1;")
            .expect("context line a");
        assert_eq!(ctx_a.old_line, Some(10));
        assert_eq!(ctx_a.new_line, Some(10));
        assert_eq!(ctx_a.section, Some(PatchSection::Unstaged));

        let rem_b = patch
            .lines
            .iter()
            .find(|l| l.text == "-let b = 2;")
            .expect("removed line b");
        assert_eq!(rem_b.old_line, Some(11));
        assert_eq!(rem_b.new_line, None);

        let add_b = patch
            .lines
            .iter()
            .find(|l| l.text == "+let b = 3;")
            .expect("added line b");
        assert_eq!(add_b.old_line, None);
        assert_eq!(add_b.new_line, Some(11));

        let ctx_c = patch
            .lines
            .iter()
            .find(|l| l.text == " let c = 4;")
            .expect("context line c");
        assert_eq!(ctx_c.old_line, Some(12));
        assert_eq!(ctx_c.new_line, Some(12));
    }

    #[test]
    fn quote_single_line_and_range_preserves_existing_composer_draft() {
        let mut app = booted(100, 30);
        crate::testing::type_text(&mut app, "Please review these changes:");
        // Move cursor into the middle of the existing draft to verify quoting appends cleanly.
        press(&mut app, "left");
        press(&mut app, "left");
        press(&mut app, "left");

        let effects = update(&mut app, Action::Command(Command::new("review.open")));
        let status_req = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(req) => Some(req),
                _ => None,
            })
            .expect("review.open requests status");
        load_files(&mut app, status_req.id);

        let patch_text = "\
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -10,3 +10,3 @@ fn main() {
 let x = 1;
-let y = 2;
+let y = 3;
 let z = 4;
";
        open_patch(&mut app, patch_text);

        // Footer advertises selection and quoting.
        let screen = render(&app);
        assert!(screen.contains("/ find"));
        assert!(screen.contains("q quote"));

        // Cursor starts on the first changed line (-let y = 2;). Move down to +let y = 3; and quote.
        press(&mut app, "down");
        press(&mut app, "q");

        // Now select a 3-line mixed range: -let y = 2;, +let y = 3;, and context let z = 4;.
        press(&mut app, "up");
        press(&mut app, "v");
        press(&mut app, "down");
        press(&mut app, "down");
        assert!(render(&app).contains("q quote (3 lines)"));

        // Pressing Esc while selecting cancels selection without leaving the patch.
        press(&mut app, "esc");
        assert!(render(&app).contains("Git changes · src/main.rs"));
        assert!(render(&app).contains("/ find"));

        // Re-select and quote the range.
        press(&mut app, "up");
        press(&mut app, "up");
        press(&mut app, "v");
        press(&mut app, "down");
        press(&mut app, "down");
        press(&mut app, "q");

        // Close patch and review overlay, then send prompt.
        press(&mut app, "esc");
        press(&mut app, "esc");
        let effects = press(&mut app, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(hl_core::EngineCommand::Prompt {
                session: app.model.active.unwrap(),
                text: concat!(
                    "Please review these changes:\n\n",
                    "`src/main.rs:L11`\n",
                    "```diff\n",
                    "+let y = 3;\n",
                    "```\n\n",
                    "`src/main.rs:L11-L12 (old L11-L12)`\n",
                    "```diff\n",
                    "-let y = 2;\n",
                    "+let y = 3;\n",
                    " let z = 4;\n",
                    "```"
                )
                .into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn collects_quotes_from_multiple_files_into_one_prompt() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);

        let patch_one = "\
diff --git a/src/main.rs b/src/main.rs
--- a/src/main.rs
+++ b/src/main.rs
@@ -1,2 +1,3 @@
 fn main() {
+    init();
 }
";
        open_patch(&mut app, patch_one);
        press(&mut app, "q");

        // Back to files, open the second file, select two removed lines with Shift+Down, and quote.
        press(&mut app, "esc");
        press(&mut app, "down");
        let patch_two = "\
diff --git a/crates/tui/src/review.rs b/crates/tui/src/review.rs
--- a/crates/tui/src/review.rs
+++ b/crates/tui/src/review.rs
@@ -20,4 +20,2 @@
 fn render() {
-    old_one();
-    old_two();
 }
";
        open_patch(&mut app, patch_two);
        press(&mut app, "shift+down");
        press(&mut app, "q");

        // Close review and submit both quotes in one prompt.
        press(&mut app, "esc");
        press(&mut app, "esc");
        let effects = press(&mut app, "enter");
        assert_eq!(
            effects,
            vec![Effect::Engine(hl_core::EngineCommand::Prompt {
                session: app.model.active.unwrap(),
                text: concat!(
                    "`src/main.rs:L2`\n",
                    "```diff\n",
                    "+    init();\n",
                    "```\n\n",
                    "`crates/tui/src/review.rs (old L21-L22)`\n",
                    "```diff\n",
                    "-    old_one();\n",
                    "-    old_two();\n",
                    "```"
                )
                .into(),
                attachments: Vec::new(),
            })]
        );
    }

    #[test]
    fn degrades_clearly_for_unlabeled_ambiguous_and_fenced_content() {
        // Unlabeled diff line without a @@ hunk header.
        let unlabeled = PatchView::parse("diff --git a/src/main.rs b/src/main.rs\n+fn main() {}\n");
        let quote = build_quote("src/main.rs", &unlabeled).expect("unlabeled line quotes cleanly");
        assert_eq!(quote.label, "src/main.rs (line numbers unavailable)");
        assert!(quote.block.contains("+fn main() {}"));

        // Combined diff hunk header (@@@ ... @@@) degrades to unlabeled.
        let combined =
            PatchView::parse("diff --cc src/main.rs\n@@@ -1,2 -1,2 +1,3 @@@\n  ctx\n++merged\n");
        let quote = build_quote("src/main.rs", &combined).expect("combined hunk degrades cleanly");
        assert_eq!(quote.label, "src/main.rs (line numbers unavailable)");

        // Selection spanning two hunks degrades to (multiple hunks) and keeps the hunk header.
        let mut multi_hunk = PatchView::parse(
            "\
@@ -1,2 +1,2 @@
-old_a
+new_a
@@ -20,2 +20,2 @@
-old_b
+new_b
",
        );
        multi_hunk.anchor = Some(1);
        multi_hunk.cursor = 5;
        let quote = build_quote("src/main.rs", &multi_hunk).expect("multi-hunk quote succeeds");
        assert_eq!(quote.label, "src/main.rs (multiple hunks)");
        assert!(quote.block.contains("@@ -20,2 +20,2 @@"));

        // Multi-section patch tags single-section quotes and degrades cross-section ranges.
        let mut multi_sec = PatchView::parse(
            "\
Staged

@@ -1,1 +1,1 @@
+staged_line

Unstaged

@@ -1,1 +1,1 @@
+unstaged_line
",
        );
        multi_sec.cursor = 3;
        let staged_quote = build_quote("src/main.rs", &multi_sec).expect("staged quote");
        assert_eq!(staged_quote.label, "src/main.rs [staged]:L1");

        multi_sec.anchor = Some(3);
        multi_sec.cursor = 8;
        let cross_quote = build_quote("src/main.rs", &multi_sec).expect("cross-section quote");
        assert_eq!(cross_quote.label, "src/main.rs (multiple diff sections)");

        // Content containing triple backticks uses a 4-backtick fence.
        let fenced = PatchView::parse("@@ -1,1 +1,2 @@\n+```rust\n+fn x() {}\n");
        let quote = build_quote("README.md", &fenced).expect("fenced content quotes cleanly");
        assert!(quote.block.contains("````diff\n+```rust\n````"));
    }

    #[test]
    fn invalid_selections_warn_without_modifying_draft() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);

        // 1. Binary file patch cannot be line-quoted.
        open_patch(
            &mut app,
            "diff --git a/logo.png b/logo.png\nBinary files a/logo.png and b/logo.png differ\n",
        );
        press(&mut app, "q");
        assert_eq!(crate::composer::draft_text(&app.composer), None);
        assert!(render(&app).contains("binary file"));

        // 2. GIT binary patch payload cannot be line-quoted.
        press(&mut app, "esc");
        open_patch(
            &mut app,
            "diff --git a/logo.png b/logo.png\nGIT binary patch\nliteral 12\nTcmZQzU|<0R00000\n",
        );
        press(&mut app, "q");
        assert_eq!(crate::composer::draft_text(&app.composer), None);

        // 3. Selecting only a metadata/header line warns and leaves draft empty.
        press(&mut app, "esc");
        open_patch(
            &mut app,
            "diff --git a/src/main.rs b/src/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
        );
        // Cursor starts on -old (index 2); move up to index 0 (diff --git).
        press(&mut app, "up");
        press(&mut app, "up");
        press(&mut app, "q");
        assert_eq!(crate::composer::draft_text(&app.composer), None);
        assert!(render(&app).contains("Select one or more diff lines"));

        // 4. Empty / no textual changes notice cannot be quoted.
        press(&mut app, "esc");
        open_patch(
            &mut app,
            "Git has no textual changes for this file. Press Esc and refresh the list.",
        );
        press(&mut app, "q");
        assert_eq!(crate::composer::draft_text(&app.composer), None);

        // 5. Oversized selection (> MAX_QUOTE_LINES) is rejected cleanly.
        let mut big = String::from("@@ -1,1 +1,205 @@\n");
        for i in 1..=205 {
            big.push_str(&format!("+line {i}\n"));
        }
        let mut big_patch = PatchView::parse(&big);
        big_patch.anchor = Some(1);
        big_patch.cursor = 205;
        let err = build_quote("src/main.rs", &big_patch).expect_err("oversized selection fails");
        assert!(err.contains("exceeds"));
    }

    #[test]
    fn quote_into_bang_prefixed_draft_suppresses_shell_execution() {
        let mut app = booted(100, 30);
        crate::testing::type_text(&mut app, "!check this");

        let effects = update(&mut app, Action::Command(Command::new("review.open")));
        let status_req = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(req) => Some(req),
                _ => None,
            })
            .expect("review.open requests status");
        load_files(&mut app, status_req.id);
        open_patch(
            &mut app,
            "diff --git a/src/main.rs b/src/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
        );
        press(&mut app, "q");
        press(&mut app, "esc");
        press(&mut app, "esc");

        let effects = press(&mut app, "enter");
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::RunShellCommand { .. })),
            "quoted diff must never trigger shell execution: {effects:?}"
        );
        assert!(matches!(
            effects.as_slice(),
            [Effect::Engine(hl_core::EngineCommand::Prompt { .. })]
        ));
    }

    #[test]
    fn quote_into_plan_slash_draft_preserves_slash_command() {
        let mut app = booted(100, 30);
        crate::testing::type_text(&mut app, "/plan check this");

        let effects = update(&mut app, Action::Command(Command::new("review.open")));
        let status_req = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(req) => Some(req),
                _ => None,
            })
            .expect("review.open requests status");
        load_files(&mut app, status_req.id);
        open_patch(
            &mut app,
            "diff --git a/src/main.rs b/src/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
        );
        press(&mut app, "q");
        press(&mut app, "esc");
        press(&mut app, "esc");

        let effects = press(&mut app, "enter");
        assert!(
            effects.iter().any(|effect| matches!(
                effect,
                Effect::Engine(hl_core::EngineCommand::SetSessionConfig {
                    setting: hl_core::SessionSetting::Mode(mode),
                    ..
                }) if mode == "plan"
            )),
            "expected /plan to switch to plan mode: {effects:?}"
        );
    }

    #[test]
    fn quote_into_queue_shell_or_commit_draft_suppresses_command_dispatch() {
        for draft in ["/queue !echo hi", "/commit"] {
            let mut app = booted(100, 30);
            crate::testing::type_text(&mut app, draft);
            if crate::composer::captures_input(&app.composer) {
                press(&mut app, "esc");
            }

            let effects = update(&mut app, Action::Command(Command::new("review.open")));
            let status_req = effects
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Review(req) => Some(req),
                    _ => None,
                })
                .expect("review.open requests status");
            load_files(&mut app, status_req.id);
            open_patch(
                &mut app,
                "diff --git a/src/main.rs b/src/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
            );
            press(&mut app, "q");
            press(&mut app, "esc");
            press(&mut app, "esc");

            let effects = press(&mut app, "enter");
            assert!(
                matches!(
                    effects.as_slice(),
                    [Effect::Engine(hl_core::EngineCommand::Prompt { .. })]
                ),
                "draft `{draft}` with diff quote must send a plain prompt, got: {effects:?}"
            );
        }
    }

    #[test]
    fn discarding_open_patch_returns_to_files_instead_of_quoting_wrong_file() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        open_patch(
            &mut app,
            "diff --git a/src/main.rs b/src/main.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
        );

        let effects = press(&mut app, "d");
        let discard_req = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Review(req) => Some(req),
                _ => None,
            })
            .expect("d requests discard");
        assert_eq!(discard_req.query, Query::Discard(files[0].path.clone()));

        // Simulate Git status returning only the second file after discarding the first.
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                discard_req.id,
                Ok(Reply::Status {
                    root: PathBuf::from("/repo"),
                    files: vec![files[1].clone()],
                }),
            )),
        );

        // Review returned to the file list, so pressing q does not quote the discarded patch
        // under the remaining file's path.
        press(&mut app, "q");
        assert_eq!(crate::composer::draft_text(&app.composer), None);
        assert!(render(&app).contains("Git changes [Working tree]"));
    }

    #[test]
    fn tab_indented_lines_preserve_tabs_in_quotes() {
        let patch = PatchView::parse("@@ -1,2 +1,2 @@\n build:\n-\tcc main.c\n+\tcc -O2 main.c\n");
        let quote = build_quote("Makefile", &patch).expect("tabbed line quotes cleanly");
        assert!(quote.block.contains("-\tcc main.c"));
    }

    #[test]
    fn preserves_no_newline_marker_in_quotes() {
        let mut added_newline =
            PatchView::parse("@@ -1 +1 @@\n-hello\n\\ No newline at end of file\n+hello\n");
        added_newline.anchor = Some(1);
        added_newline.cursor = 3;
        let quote = build_quote("src/main.rs", &added_newline).expect("final-newline quote");
        assert!(
            quote
                .block
                .contains("-hello\n\\ No newline at end of file\n+hello")
        );

        let mut removed_newline =
            PatchView::parse("@@ -1 +1 @@\n-hello\n+hello\n\\ No newline at end of file\n");
        removed_newline.anchor = Some(1);
        removed_newline.cursor = 3;
        let quote =
            build_quote("src/main.rs", &removed_newline).expect("trailing no-newline quote");
        assert!(
            quote
                .block
                .contains("-hello\n+hello\n\\ No newline at end of file")
        );
    }

    #[test]
    fn parses_blank_context_lines_with_suppress_blank_empty() {
        let mut patch = PatchView::parse(
            "@@ -10,4 +10,4 @@\n let a = 1;\n\n-let b = 2;\n+let b = 3;\n let c = 4;\n",
        );
        // Blank context line at index 2 has old=11, new=11.
        assert_eq!(patch.lines[2].kind, LineKind::Context);
        assert_eq!(patch.lines[2].old_line, Some(11));
        assert_eq!(patch.lines[2].new_line, Some(11));
        // Later changed and context lines keep accurate numbering.
        assert_eq!(patch.lines[3].old_line, Some(12));
        assert_eq!(patch.lines[4].new_line, Some(12));
        assert_eq!(patch.lines[5].kind, LineKind::Context);
        assert_eq!(patch.lines[5].old_line, Some(13));
        assert_eq!(patch.lines[5].new_line, Some(13));

        patch.cursor = 5;
        let quote = build_quote("src/main.rs", &patch).expect("later context line quotes cleanly");
        assert_eq!(quote.label, "src/main.rs:L13");

        // Truncated patches still treat the blank line before "Patch truncated." as Meta.
        let truncated = PatchView::parse("@@ -1,5 +1,5 @@\n a\n\nPatch truncated.\n");
        assert_eq!(truncated.lines[2].kind, LineKind::Meta);
        assert_eq!(truncated.lines[3].kind, LineKind::Meta);
    }
}

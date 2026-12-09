use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::layout::review_body;
use crate::theme::Role;
use crate::ui;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use similar::ChangeTag;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub status: [u8; 2],
    pub path: PathBuf,
    pub previous: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    Status,
    Patch {
        file: Change,
        ignore_whitespace: bool,
    },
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
    ignore_whitespace: bool,
    pending: bool,
    error: Option<String>,
}

struct PatchSearch {
    query: String,
    editing: bool,
    current: usize,
    matches: Vec<usize>,
}

enum Page {
    Files,
    Patch {
        text: String,
        row: u16,
        col: u16,
        search: Option<PatchSearch>,
    },
}

pub fn commands() -> Vec<CommandSpec> {
    [
        ("review.open", "Git changes: review the active workspace"),
        ("review.refresh", "Git changes: refresh"),
        ("review.patch", "Git changes: open the selected patch"),
        (
            "review.toggleSource",
            "Git changes: switch between Git and session diffs",
        ),
        (
            "review.toggleWhitespace",
            "Git changes: toggle whitespace changes",
        ),
        ("review.find", "Git changes: find in patch"),
        ("review.findNext", "Git changes: next patch match"),
        ("review.findPrev", "Git changes: previous patch match"),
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
                ignore_whitespace: false,
                pending: false,
                error: None,
            });
            return dispatch("review.refresh");
        }
        Msg::Key(key) => {
            if let Some(open) = &mut state.open
                && let Page::Patch {
                    text, row, search, ..
                } = &mut open.page
            {
                let body_height = review_body(cx.layout.area).height;
                if let Some(active) = search.as_mut()
                    && active.editing
                {
                    match key.code {
                        KeyCode::Esc => {
                            *search = None;
                        }
                        KeyCode::Char('g') if key.modifiers == KeyModifiers::CONTROL => {
                            if !active.matches.is_empty() {
                                active.current = (active.current + 1) % active.matches.len();
                                jump_to_match(text, row, active, body_height);
                            }
                        }
                        KeyCode::Char('g' | 'G')
                            if key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT) =>
                        {
                            if !active.matches.is_empty() {
                                active.current = (active.current + active.matches.len() - 1)
                                    % active.matches.len();
                                jump_to_match(text, row, active, body_height);
                            }
                        }
                        KeyCode::Enter if key.modifiers == KeyModifiers::SHIFT => {
                            if !active.matches.is_empty() {
                                active.current = (active.current + active.matches.len() - 1)
                                    % active.matches.len();
                                jump_to_match(text, row, active, body_height);
                            }
                        }
                        KeyCode::Enter => {
                            if active.query.is_empty() {
                                *search = None;
                            } else {
                                active.editing = false;
                                jump_to_match(text, row, active, body_height);
                            }
                        }
                        KeyCode::Backspace => {
                            active.query.pop();
                            active.matches = find_patch_matches(text, &active.query);
                            active.current = 0;
                            jump_to_match(text, row, active, body_height);
                        }
                        KeyCode::Char(c)
                            if !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                        {
                            active.query.push(c);
                            active.matches = find_patch_matches(text, &active.query);
                            active.current = 0;
                            jump_to_match(text, row, active, body_height);
                        }
                        _ => {}
                    }
                    return Vec::new();
                }
                if search.is_some() {
                    if key.code == KeyCode::Esc {
                        *search = None;
                        return Vec::new();
                    }
                    let is_next = (matches!(key.code, KeyCode::Char('n') | KeyCode::Enter)
                        && key.modifiers.is_empty())
                        || (key.code == KeyCode::Char('g')
                            && key.modifiers == KeyModifiers::CONTROL);
                    let is_prev = key.code == KeyCode::Char('N')
                        || (key.code == KeyCode::Char('n') && key.modifiers == KeyModifiers::SHIFT)
                        || (key.code == KeyCode::Enter && key.modifiers == KeyModifiers::SHIFT)
                        || (matches!(key.code, KeyCode::Char('g') | KeyCode::Char('G'))
                            && key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT));
                    if is_next {
                        return dispatch("review.findNext");
                    }
                    if is_prev {
                        return dispatch("review.findPrev");
                    }
                }
            }
            let id = match key.code {
                KeyCode::Esc => "review.back",
                KeyCode::Enter => "review.patch",
                KeyCode::Tab => "review.toggleSource",
                KeyCode::Char('r') => "review.refresh",
                KeyCode::Char('w') => "review.toggleWhitespace",
                KeyCode::Char('/') => "review.find",
                KeyCode::Char('n') => "review.findNext",
                KeyCode::Char('N') => "review.findPrev",
                KeyCode::Char('s') => "review.stage",
                KeyCode::Char('u') => "review.unstage",
                KeyCode::Char('d') => "review.discard",
                KeyCode::Char('e') => "review.edit",
                KeyCode::Char('c') => return dispatch("git.commit"),
                KeyCode::Char('P') => return dispatch("git.push"),
                KeyCode::Char('p') => return dispatch("git.pr"),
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

    let Some(open) = &mut state.open else {
        return Vec::new();
    };
    let query = match msg {
        Msg::Loaded(id, reply) if id == state.generation => {
            open.pending = false;
            match reply {
                Ok(Reply::Status { root, mut files }) => {
                    sort_changes(&mut files);
                    let selected = open.files.get(open.selected).map(|file| &file.path);
                    open.selected = selected
                        .and_then(|path| files.iter().position(|file| &file.path == path))
                        .unwrap_or(0);
                    open.cwd = root;
                    open.files = files;
                }
                Ok(Reply::Patch(text)) => {
                    let body_height = review_body(cx.layout.area).height;
                    let preserved_search = match &mut open.page {
                        Page::Patch { search, .. } => search.take(),
                        Page::Files => None,
                    };
                    let mut row = 0;
                    let search = preserved_search.map(|mut s| {
                        s.matches = find_patch_matches(&text, &s.query);
                        s.current = s.current.min(s.matches.len().saturating_sub(1));
                        jump_to_match(&text, &mut row, &mut s, body_height);
                        s
                    });
                    open.page = Page::Patch {
                        text,
                        row,
                        col: 0,
                        search,
                    };
                }
                Err(error) => open.error = Some(error),
            }
            return Vec::new();
        }
        Msg::Command(command) => match command.id.as_str() {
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
            "review.toggleWhitespace" => {
                if open.source == Source::Git && open.pending {
                    return Vec::new();
                }
                open.ignore_whitespace = !open.ignore_whitespace;
                if !matches!(open.page, Page::Patch { .. }) {
                    return Vec::new();
                }
                match open.source {
                    Source::Git => {
                        let Some(file) = open.files.get(open.selected) else {
                            return Vec::new();
                        };
                        Query::Patch {
                            file: file.clone(),
                            ignore_whitespace: open.ignore_whitespace,
                        }
                    }
                    Source::Session => {
                        let diffs = sorted_session_diffs(cx.model.active_transcript());
                        let Some(diff) = diffs.get(open.selected) else {
                            return Vec::new();
                        };
                        let text = session_patch(
                            diff.old_text.as_deref(),
                            &diff.new_text,
                            &diff.path,
                            open.ignore_whitespace,
                        );
                        let body_height = review_body(cx.layout.area).height;
                        let preserved_search = match &mut open.page {
                            Page::Patch { search, .. } => search.take(),
                            Page::Files => None,
                        };
                        let mut row = 0;
                        let search = preserved_search.map(|mut s| {
                            s.matches = find_patch_matches(&text, &s.query);
                            s.current = s.current.min(s.matches.len().saturating_sub(1));
                            jump_to_match(&text, &mut row, &mut s, body_height);
                            s
                        });
                        open.page = Page::Patch {
                            text,
                            row,
                            col: 0,
                            search,
                        };
                        return Vec::new();
                    }
                }
            }
            "review.find" => {
                if let Page::Patch { search, .. } = &mut open.page {
                    if let Some(existing) = search.as_mut() {
                        existing.editing = true;
                    } else {
                        *search = Some(PatchSearch {
                            query: String::new(),
                            editing: true,
                            current: 0,
                            matches: Vec::new(),
                        });
                    }
                }
                return Vec::new();
            }
            "review.findNext" => {
                if let Page::Patch {
                    text,
                    row,
                    search: Some(search),
                    ..
                } = &mut open.page
                    && !search.matches.is_empty()
                {
                    search.current = (search.current + 1) % search.matches.len();
                    jump_to_match(text, row, search, review_body(cx.layout.area).height);
                }
                return Vec::new();
            }
            "review.findPrev" => {
                if let Page::Patch {
                    text,
                    row,
                    search: Some(search),
                    ..
                } = &mut open.page
                    && !search.matches.is_empty()
                {
                    search.current =
                        (search.current + search.matches.len() - 1) % search.matches.len();
                    jump_to_match(text, row, search, review_body(cx.layout.area).height);
                }
                return Vec::new();
            }
            "review.refresh" => match open.source {
                Source::Git => match &open.page {
                    Page::Files => Query::Status,
                    Page::Patch { .. } => {
                        let Some(file) = open.files.get(open.selected) else {
                            return Vec::new();
                        };
                        Query::Patch {
                            file: file.clone(),
                            ignore_whitespace: open.ignore_whitespace,
                        }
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
                        Query::Patch {
                            file: file.clone(),
                            ignore_whitespace: open.ignore_whitespace,
                        }
                    }
                    Source::Session => {
                        let diffs = sorted_session_diffs(cx.model.active_transcript());
                        let Some(diff) = diffs.get(open.selected) else {
                            return Vec::new();
                        };
                        let text = session_patch(
                            diff.old_text.as_deref(),
                            &diff.new_text,
                            &diff.path,
                            open.ignore_whitespace,
                        );
                        open.page = Page::Patch {
                            text,
                            row: 0,
                            col: 0,
                            search: None,
                        };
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
            "review.edit" => {
                let path = match open.source {
                    Source::Git => open
                        .files
                        .get(open.selected)
                        .map(|file| open.cwd.join(&file.path)),
                    Source::Session => sorted_session_diffs(cx.model.active_transcript())
                        .get(open.selected)
                        .map(|d| open.cwd.join(&d.path)),
                };
                return path
                    .map(|path| Action::Effect(Effect::OpenInEditor(path)))
                    .into_iter()
                    .collect();
            }
            "review.back" => {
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
                let session_count = sorted_session_diffs(cx.model.active_transcript()).len();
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
        "review.up" => -1,
        "review.down" => 1,
        "review.pageUp" => -(page_height as isize),
        "review.pageDown" => page_height as isize,
        _ => 0,
    };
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
        Page::Patch {
            text,
            row,
            col,
            search,
        } => {
            let viewport = if search.is_some() && page_height > 1 {
                page_height - 1
            } else {
                page_height
            };
            let limit = text.lines().count().saturating_sub(usize::from(viewport));
            *row = (usize::from(*row).saturating_add_signed(delta).min(limit)) as u16;
            *col = match id {
                "review.left" => col.saturating_sub(8),
                "review.right" => col.saturating_add(8),
                _ => *col,
            };
        }
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(open) = &state.open else {
        return;
    };
    let session_diffs = sorted_session_diffs(cx.model.active_transcript());
    let ws_suffix = if open.ignore_whitespace { " · -w" } else { "" };
    let title = match (&open.source, &open.page) {
        (Source::Git, Page::Files) => format!("Git changes [Working tree]{ws_suffix}"),
        (Source::Session, Page::Files) => {
            format!("Session diffs ({} files){ws_suffix}", session_diffs.len())
        }
        (Source::Git, Page::Patch { .. }) => format!(
            "Git changes · {}{ws_suffix}",
            open.files
                .get(open.selected)
                .map_or_else(String::new, |f| display_path(&f.path))
        ),
        (Source::Session, Page::Patch { .. }) => format!(
            "Session diff · {}{ws_suffix}",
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
            Page::Patch {
                text,
                row,
                col,
                search,
            } => {
                let mut patch_area = body;
                if let Some(search) = search
                    && patch_area.height > 1
                {
                    let count = if search.matches.is_empty() {
                        "0 matches".to_owned()
                    } else {
                        format!(
                            "{}/{}",
                            search.current.min(search.matches.len() - 1) + 1,
                            search.matches.len()
                        )
                    };
                    let bar = if search.editing {
                        format!(
                            " Find: {}_   ({count})   Enter confirm · Esc close",
                            search.query
                        )
                    } else {
                        format!(
                            " Find: {}   ({count})   n next · N prev · / edit · Esc clear",
                            search.query
                        )
                    };
                    buf.set_style(
                        Rect::new(patch_area.x, patch_area.y, patch_area.width, 1),
                        cx.theme.pair(Role::Text, Role::HeaderBg),
                    );
                    buf.set_stringn(
                        patch_area.x,
                        patch_area.y,
                        bar,
                        usize::from(patch_area.width),
                        cx.theme.pair(Role::Accent, Role::HeaderBg),
                    );
                    patch_area.y += 1;
                    patch_area.height -= 1;
                }
                let active_line = search
                    .as_ref()
                    .and_then(|s| s.matches.get(s.current).copied());
                let query = search
                    .as_ref()
                    .map(|s| s.query.as_str())
                    .filter(|q| !q.is_empty());
                let start_row = usize::from(*row);
                let lines: Vec<_> = text
                    .lines()
                    .enumerate()
                    .skip(start_row)
                    .take(usize::from(patch_area.height))
                    .map(|(line_index, line)| {
                        let role = match line.as_bytes().first() {
                            Some(b'+') => Role::DiffAdd,
                            Some(b'-') => Role::DiffRemove,
                            Some(b'@') => Role::DiffHunk,
                            _ => Role::Text,
                        };
                        let is_active = active_line == Some(line_index);
                        let mut base_style = cx.theme.fg(role);
                        if is_active {
                            base_style = base_style.patch(cx.theme.bg(Role::SelectionBg));
                        }
                        if let Some(query) = query {
                            let ranges = match_ranges(line, query);
                            if !ranges.is_empty() {
                                let match_style = if is_active {
                                    cx.theme.pair(Role::TextInverse, Role::Accent)
                                } else {
                                    cx.theme.pair(Role::TextInverse, Role::Warning)
                                };
                                let mut spans = Vec::with_capacity(ranges.len() * 2 + 1);
                                let mut cursor = 0;
                                for (start, end) in ranges {
                                    if start > cursor {
                                        spans.push(Span::styled(&line[cursor..start], base_style));
                                    }
                                    spans.push(Span::styled(&line[start..end], match_style));
                                    cursor = end;
                                }
                                if cursor < line.len() {
                                    spans.push(Span::styled(&line[cursor..], base_style));
                                }
                                return Line::from(spans).style(base_style);
                            }
                        }
                        Line::styled(line, base_style)
                    })
                    .collect();
                Paragraph::new(lines)
                    .scroll((0, *col))
                    .render(patch_area, buf);
            }
        }
    }
    let help = match (&open.source, &open.page) {
        (Source::Git, Page::Files) => {
            "Enter diff · s stage · u unstage · d discard · c commit · P push · p PR · e edit · Tab session diffs · Esc close"
        }
        (Source::Session, Page::Files) => "Enter diff · e edit · Tab Git changes · Esc close",
        (_, Page::Patch { search, .. }) => {
            if search.is_some() {
                "Arrows scroll · n/N next/prev · / find · w whitespace · r refresh · Esc clear search"
            } else {
                "Arrows scroll · / find · w whitespace · r refresh · Esc files"
            }
        }
    };
    buf.set_stringn(
        inner.x,
        inner.bottom() - 1,
        help,
        usize::from(inner.width),
        cx.theme.fg(Role::TextMuted),
    );
}

fn sort_changes(files: &mut [Change]) {
    files.sort_by_key(|file| is_generated_artifact(&file.path));
}

fn sorted_session_diffs(
    transcript: Option<&crate::transcript::Transcript>,
) -> Vec<&hl_core::FileDiff> {
    let mut diffs = transcript
        .map(crate::transcript::Transcript::diffs)
        .unwrap_or_default();
    diffs.sort_by_key(|diff| is_generated_artifact(&diff.path));
    diffs
}

fn is_generated_artifact(path: &Path) -> bool {
    if let Some(parent) = path.parent() {
        for component in parent.components() {
            if let Component::Normal(part) = component
                && let Some(dir) = part.to_str()
                && matches!(
                    dir,
                    "node_modules"
                        | "target"
                        | "dist"
                        | ".next"
                        | ".nuxt"
                        | "coverage"
                        | "__pycache__"
                        | "generated"
                        | "__generated__"
                )
            {
                return true;
            }
        }
    }

    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();

    if matches!(
        lower.as_str(),
        "cargo.lock"
            | "package-lock.json"
            | "npm-shrinkwrap.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "bun.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "uv.lock"
            | "pipfile.lock"
            | "pdm.lock"
            | "gemfile.lock"
            | "composer.lock"
            | "go.sum"
            | "flake.lock"
            | "mix.lock"
            | "pubspec.lock"
            | "package.resolved"
            | "podfile.lock"
            | "gradle.lockfile"
            | "packages.lock.json"
            | "deno.lock"
            | "conan.lock"
            | "renv.lock"
            | "stack.yaml.lock"
            | "cabal.project.freeze"
    ) {
        return true;
    }

    const GENERATED_SUFFIXES: &[&str] = &[
        ".min.js",
        ".min.css",
        ".min.mjs",
        ".min.cjs",
        ".pb.go",
        ".pb.rs",
        ".pb.cc",
        ".pb.h",
        "_pb2.py",
        "_pb2.pyi",
        ".pb.ts",
        ".generated.rs",
        ".generated.ts",
        ".generated.js",
        ".generated.cs",
        ".g.dart",
        ".freezed.dart",
    ];
    if GENERATED_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        return true;
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let ext_lower = ext.to_ascii_lowercase();
        if matches!(
            ext_lower.as_str(),
            "lock"
                | "map"
                | "snap"
                | "tsbuildinfo"
                | "wasm"
                | "pyc"
                | "pyo"
                | "class"
                | "o"
                | "obj"
                | "so"
                | "dylib"
                | "dll"
                | "a"
                | "lib"
                | "exe"
        ) {
            return true;
        }
    }

    false
}

fn session_patch(
    old_text: Option<&str>,
    new_text: &str,
    path: &Path,
    ignore_whitespace: bool,
) -> String {
    let old = old_text.unwrap_or_default();
    if !ignore_whitespace {
        return similar::TextDiff::from_lines(old, new_text)
            .unified_diff()
            .header(
                &format!("a/{}", path.display()),
                &format!("b/{}", path.display()),
            )
            .to_string();
    }

    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new_text.lines().collect();
    let old_norm: Vec<String> = old_lines
        .iter()
        .map(|line| line.chars().filter(|c| !c.is_whitespace()).collect())
        .collect();
    let new_norm: Vec<String> = new_lines
        .iter()
        .map(|line| line.chars().filter(|c| !c.is_whitespace()).collect())
        .collect();
    let old_refs: Vec<&str> = old_norm.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_norm.iter().map(String::as_str).collect();
    let diff = similar::TextDiff::from_slices(&old_refs, &new_refs);
    let groups = diff.grouped_ops(3);
    if groups.is_empty() {
        return "No non-whitespace changes for this file. Press w to show whitespace changes."
            .into();
    }

    let mut out = format!("--- a/{}\n+++ b/{}\n", path.display(), path.display());
    for group in groups {
        let old_start = group.first().map_or(0, |op| op.old_range().start);
        let old_end = group.last().map_or(0, |op| op.old_range().end);
        let new_start = group.first().map_or(0, |op| op.new_range().start);
        let new_end = group.last().map_or(0, |op| op.new_range().end);
        let old_len = old_end - old_start;
        let new_len = new_end - new_start;
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            if old_len == 0 {
                old_start
            } else {
                old_start + 1
            },
            old_len,
            if new_len == 0 {
                new_start
            } else {
                new_start + 1
            },
            new_len,
        ));
        for op in group {
            for change in diff.iter_changes(&op) {
                match change.tag() {
                    ChangeTag::Equal => {
                        let line = change
                            .new_index()
                            .and_then(|i| new_lines.get(i))
                            .or_else(|| change.old_index().and_then(|i| old_lines.get(i)))
                            .copied()
                            .unwrap_or_default();
                        out.push(' ');
                        out.push_str(line);
                        out.push('\n');
                    }
                    ChangeTag::Delete => {
                        if let Some(line) = change.old_index().and_then(|i| old_lines.get(i)) {
                            out.push('-');
                            out.push_str(line);
                            out.push('\n');
                        }
                    }
                    ChangeTag::Insert => {
                        if let Some(line) = change.new_index().and_then(|i| new_lines.get(i)) {
                            out.push('+');
                            out.push_str(line);
                            out.push('\n');
                        }
                    }
                }
            }
        }
    }
    out
}

fn find_patch_matches(text: &str, query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    text.lines()
        .enumerate()
        .filter_map(|(index, line)| (!match_ranges(line, query).is_empty()).then_some(index))
        .collect()
}

fn match_ranges(line: &str, query: &str) -> Vec<(usize, usize)> {
    if query.is_empty() || line.is_empty() {
        return Vec::new();
    }
    let mut ranges = Vec::new();
    if query.is_ascii() {
        let haystack = line.as_bytes();
        let needle = query.as_bytes();
        if needle.len() > haystack.len() {
            return ranges;
        }
        let mut i = 0;
        while i + needle.len() <= haystack.len() {
            if haystack[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                ranges.push((i, i + needle.len()));
                i += needle.len();
            } else {
                i += 1;
            }
        }
        return ranges;
    }

    let needle: Vec<char> = query.to_lowercase().chars().collect();
    if needle.is_empty() {
        return ranges;
    }
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let mut j = i;
        let mut matched = 0;
        while j < chars.len() && matched < needle.len() {
            let lowered: Vec<char> = chars[j].1.to_lowercase().collect();
            if matched + lowered.len() > needle.len()
                || needle[matched..matched + lowered.len()] != lowered[..]
            {
                break;
            }
            matched += lowered.len();
            j += 1;
        }
        if matched == needle.len() {
            let start = chars[i].0;
            let end = chars.get(j).map_or(line.len(), |(idx, _)| *idx);
            ranges.push((start, end));
            i = j;
        } else {
            i += 1;
        }
    }
    ranges
}

fn jump_to_match(text: &str, row: &mut u16, search: &mut PatchSearch, body_height: u16) {
    if search.matches.is_empty() {
        search.current = 0;
        return;
    }
    search.current %= search.matches.len();
    let target = search.matches[search.current];
    let viewport = if body_height > 1 {
        body_height - 1
    } else {
        body_height.max(1)
    };
    let limit = text.lines().count().saturating_sub(usize::from(viewport));
    if target < usize::from(*row) || target >= usize::from(*row) + usize::from(viewport) {
        *row = target
            .saturating_sub(usize::from(viewport) / 2)
            .min(limit)
            .min(usize::from(u16::MAX)) as u16;
    }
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
        let files = vec![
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

    fn review_request(effects: Vec<Effect>) -> Option<Request> {
        effects.into_iter().find_map(|effect| match effect {
            Effect::Review(request) => Some(request),
            _ => None,
        })
    }

    fn realistic_patch() -> String {
        let mut patch = String::from(
            "Unstaged\n\n\
             diff --git a/crates/tui/src/review.rs b/crates/tui/src/review.rs\n\
             index 1234567..89abcdef 100644\n\
             --- a/crates/tui/src/review.rs\n\
             +++ b/crates/tui/src/review.rs\n\
             @@ -10,6 +10,9 @@ pub struct Review {\n\
              use std::path::PathBuf;\n\
             -let timeout = 5;\n\
             +let timeout = 30;\n\
             +let retry_budget = 3;\n",
        );
        for i in 1..=35 {
            patch.push_str(&format!(" // context line {i}\n"));
        }
        patch.push_str(
            "@@ -60,4 +63,6 @@ fn execute() {\n\
             -    run_once(timeout);\n\
             +    run_with_retry(timeout, retry_budget);\n\
             +    log_timeout(TIMEOUT_DEFAULT);\n\
              }\n",
        );
        patch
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
    fn generated_lockfiles_and_artifacts_sort_after_hand_written_files() {
        let (mut app, request) = open_review();
        let files = vec![
            Change {
                status: *b" M",
                path: PathBuf::from("Cargo.lock"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("Cargo.toml"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("dist/app.min.js"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("package-lock.json"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("proto/service.pb.go"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("src/build/util.rs"),
                previous: None,
            },
            Change {
                status: *b" M",
                path: PathBuf::from("src/main.rs"),
                previous: None,
            },
            Change {
                status: *b"??",
                path: PathBuf::from("tests/__snapshots__/diff.snap"),
                previous: None,
            },
        ];
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                request.id,
                Ok(Reply::Status {
                    root: PathBuf::from("/repo"),
                    files,
                }),
            )),
        );
        let screen = render(&app);
        let cargo_toml = screen.find("Cargo.toml").expect("Cargo.toml shown");
        let build_util = screen
            .find("src/build/util.rs")
            .expect("src/build/util.rs shown");
        let main_rs = screen.find("src/main.rs").expect("src/main.rs shown");
        let cargo_lock = screen.find("Cargo.lock").expect("Cargo.lock shown");
        let dist_js = screen
            .find("dist/app.min.js")
            .expect("dist/app.min.js shown");
        let pkg_lock = screen
            .find("package-lock.json")
            .expect("package-lock.json shown");
        let pb_go = screen
            .find("proto/service.pb.go")
            .expect("proto/service.pb.go shown");
        let snap = screen
            .find("tests/__snapshots__/diff.snap")
            .expect("snapshot shown");

        assert!(cargo_toml < build_util && build_util < main_rs);
        assert!(main_rs < cargo_lock);
        assert!(cargo_lock < dist_js && dist_js < pkg_lock && pkg_lock < pb_go && pb_go < snap);

        // First selected file is Cargo.toml (hand-written), not Cargo.lock.
        let stage_req = review_request(press(&mut app, "s")).expect("stage targets first file");
        assert_eq!(stage_req.query, Query::Stage(PathBuf::from("Cargo.toml")));
    }

    #[test]
    fn enter_requests_the_selected_patch_and_escape_closes_review() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        let patch_request =
            review_request(press(&mut app, "enter")).expect("enter requests the selected patch");
        assert_eq!(
            patch_request.query,
            Query::Patch {
                file: files[0].clone(),
                ignore_whitespace: false,
            }
        );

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
    fn toggle_whitespace_requests_git_diff_with_ignore_whitespace() {
        let (mut app, request) = open_review();
        let files = load_files(&mut app, request.id);
        let patch_request = review_request(press(&mut app, "enter")).expect("open patch");
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(realistic_patch())),
            )),
        );
        assert!(!render(&app).contains("· -w"));

        let ws_request = review_request(press(&mut app, "w")).expect("w re-requests patch with -w");
        assert_eq!(
            ws_request.query,
            Query::Patch {
                file: files[0].clone(),
                ignore_whitespace: true,
            }
        );
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                ws_request.id,
                Ok(Reply::Patch(
                    "No non-whitespace changes for this file. Press w to show whitespace changes."
                        .into(),
                )),
            )),
        );
        let screen = render(&app);
        assert!(screen.contains("· -w"));
        assert!(screen.contains("No non-whitespace changes"));

        let restore_request =
            review_request(press(&mut app, "w")).expect("second w restores whitespace");
        assert_eq!(
            restore_request.query,
            Query::Patch {
                file: files[0].clone(),
                ignore_whitespace: false,
            }
        );
    }

    #[test]
    fn session_patch_ignore_whitespace_filters_whitespace_only_changes() {
        let path = Path::new("src/worker.rs");
        let old = "fn run() {\n    let a = 1;\n    let b = 2;\n}\n";
        let ws_only = "fn run() {\n        let a = 1;\n    let b = 2;\n}\n";
        let full = session_patch(Some(old), ws_only, path, false);
        assert!(full.contains("-    let a = 1;"), "{full}");
        assert!(full.contains("+        let a = 1;"), "{full}");

        let hidden = session_patch(Some(old), ws_only, path, true);
        assert!(hidden.contains("No non-whitespace changes"), "{hidden}");

        let mixed = "fn run() {\n        let a = 1;\n    let b = 3;\n}\n";
        let mixed_hidden = session_patch(Some(old), mixed, path, true);
        assert!(mixed_hidden.contains("-    let b = 2;"), "{mixed_hidden}");
        assert!(mixed_hidden.contains("+    let b = 3;"), "{mixed_hidden}");
        assert!(!mixed_hidden.contains("-    let a = 1;"), "{mixed_hidden}");
    }

    #[test]
    fn find_in_patch_navigates_next_prev_and_does_not_trigger_git_mutations() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        let patch_request = review_request(press(&mut app, "enter")).expect("open patch");
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(realistic_patch())),
            )),
        );

        // Open search and type a query containing letters that are shortcuts outside search (s/u/d/w).
        press(&mut app, "/");
        let effects = type_text(&mut app, "timeout");
        assert!(
            review_request(effects).is_none(),
            "typing in patch search must not trigger Git actions"
        );
        let screen = render(&app);
        assert!(screen.contains("Find: timeout_"));
        assert!(screen.contains("(1/5)"), "{screen}");

        // Confirm search, then jump next across hunks and wrap around.
        press(&mut app, "enter");
        assert!(render(&app).contains("(1/5)"));

        press(&mut app, "n");
        assert!(render(&app).contains("(2/5)"));

        press(&mut app, "n");
        let screen = render(&app);
        assert!(screen.contains("(3/5)"), "{screen}");
        assert!(screen.contains("run_once(timeout);"));

        press(&mut app, "n");
        let screen = render(&app);
        assert!(screen.contains("(4/5)"), "{screen}");
        assert!(screen.contains("run_with_retry(timeout, retry_budget);"));

        press(&mut app, "n");
        let screen = render(&app);
        assert!(screen.contains("(5/5)"), "{screen}");
        assert!(screen.contains("log_timeout(TIMEOUT_DEFAULT);"));

        // Wrap forward to 1/5, then backward with Shift+N to 5/5.
        press(&mut app, "n");
        assert!(render(&app).contains("(1/5)"));

        press(&mut app, "shift+n");
        let screen = render(&app);
        assert!(screen.contains("(5/5)"), "{screen}");
        assert!(screen.contains("log_timeout(TIMEOUT_DEFAULT);"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(KeyCode::Char('N'), KeyModifiers::SHIFT)),
        );
        assert!(render(&app).contains("(4/5)"));

        // First Esc clears search while staying in the patch; second Esc returns to file list.
        press(&mut app, "esc");
        let screen = render(&app);
        assert!(!screen.contains("Find: timeout"));
        assert!(screen.contains("Git changes · src/main.rs"));

        press(&mut app, "esc");
        assert!(render(&app).contains("Git changes [Working tree]"));
    }

    #[test]
    fn match_ranges_handles_ascii_and_unicode_case_insensitively() {
        assert_eq!(
            match_ranges("+let Foo = foo();", "FOO"),
            vec![(5, 8), (11, 14)]
        );
        assert_eq!(
            match_ranges("+let café = CAFÉ;", "café"),
            vec![(5, 10), (13, 18)]
        );
        assert!(match_ranges("+let x = 1;", "").is_empty());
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
            let request =
                review_request(press(&mut app, key)).expect("file action requests a Git mutation");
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

    #[test]
    fn search_navigation_supports_ctrl_g_ctrl_shift_g_shift_enter_and_empty_enter_closes() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        let patch_request =
            review_request(press(&mut app, "enter")).expect("Enter requests the patch");
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(realistic_patch())),
            )),
        );

        // Pressing Enter on an empty search query closes the Find bar.
        press(&mut app, "/");
        assert!(render(&app).contains("Find:"));
        press(&mut app, "enter");
        assert!(!render(&app).contains("Find:"));

        // While editing: Ctrl+G advances, Ctrl+Shift+G (lowercase and uppercase G) and Shift+Enter go back.
        press(&mut app, "/");
        type_text(&mut app, "timeout");
        assert!(render(&app).contains("(1/5)"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        );
        assert!(render(&app).contains("(2/5)"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(
                KeyCode::Char('G'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            )),
        );
        assert!(render(&app).contains("(1/5)"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(
                KeyCode::Char('g'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            )),
        );
        assert!(render(&app).contains("(5/5)"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        );
        assert!(render(&app).contains("(4/5)"));

        // Confirm search, then test non-editing Ctrl+G, Ctrl+Shift+G, and Shift+Enter.
        press(&mut app, "enter");
        update(
            &mut app,
            Action::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
        );
        assert!(render(&app).contains("(5/5)"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(
                KeyCode::Char('G'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            )),
        );
        assert!(render(&app).contains("(4/5)"));

        update(
            &mut app,
            Action::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT)),
        );
        assert!(render(&app).contains("(3/5)"));
    }

    #[test]
    fn toggle_whitespace_ignored_while_pending_and_preserves_active_search() {
        let (mut app, request) = open_review();
        load_files(&mut app, request.id);
        let patch_request =
            review_request(press(&mut app, "enter")).expect("Enter requests the patch");
        update(
            &mut app,
            Action::Review(Msg::Loaded(
                patch_request.id,
                Ok(Reply::Patch(realistic_patch())),
            )),
        );

        press(&mut app, "/");
        type_text(&mut app, "timeout");
        press(&mut app, "enter");
        assert!(render(&app).contains("(1/5)"));

        let ws_request =
            review_request(press(&mut app, "w")).expect("w requests a whitespace-ignored patch");
        assert!(matches!(
            ws_request.query,
            Query::Patch {
                ignore_whitespace: true,
                ..
            }
        ));
        assert!(render(&app).contains("· -w"));

        // Pressing w again while the Git request is still pending must not desync the -w indicator.
        assert!(review_request(press(&mut app, "w")).is_none());
        assert!(render(&app).contains("· -w"));

        update(
            &mut app,
            Action::Review(Msg::Loaded(
                ws_request.id,
                Ok(Reply::Patch(
                    "Unstaged\n\n@@ -1,2 +1,2 @@\n-let timeout = 5;\n+let x = 1;\n".into(),
                )),
            )),
        );
        let screen = render(&app);
        assert!(screen.contains("· -w"), "{screen}");
        assert!(screen.contains("Find: timeout"), "{screen}");
        assert!(screen.contains("(1/1)"), "{screen}");
    }

    #[test]
    fn sorted_session_diffs_places_generated_artifacts_after_hand_written_files() {
        let mut transcript = crate::transcript::Transcript::default();
        for path in [
            "Cargo.lock",
            "src/lib.rs",
            "dist/bundle.js",
            "crates/tui/src/review.rs",
        ] {
            transcript.apply(&hl_core::AgentEvent::Diff(hl_core::FileDiff {
                path: PathBuf::from(path),
                old_text: Some("a\n".into()),
                new_text: "b\n".into(),
            }));
        }
        let paths: Vec<_> = sorted_session_diffs(Some(&transcript))
            .into_iter()
            .map(|diff| diff.path.clone())
            .collect();
        assert_eq!(
            paths,
            vec![
                PathBuf::from("src/lib.rs"),
                PathBuf::from("crates/tui/src/review.rs"),
                PathBuf::from("Cargo.lock"),
                PathBuf::from("dist/bundle.js"),
            ]
        );
    }
}

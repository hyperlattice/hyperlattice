use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec, Registry};
use crate::model::Model;
use crate::prefs::{CommandUse, Prefs};
use crate::settings::Page;
use crate::theme::Role;
use crate::ui;
use compact_str::CompactString;
use hl_core::{ProjectId, SessionId};
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Matcher, Utf32Str};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use rayon::prelude::*;
use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub struct State {
    open: bool,
    query: String,
    selected: usize,
    entries: RefCell<Option<EntryCache>>,
    recent: Vec<CommandUse>,
    uses: u64,
}

const RECENT_LIMIT: usize = 32;

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.recent.clear();
    for used in &prefs.palette_recent {
        if state.recent.len() == RECENT_LIMIT {
            break;
        }
        if !used.command.is_empty()
            && !state
                .recent
                .iter()
                .any(|recent| recent.command == used.command)
        {
            state.recent.push(used.clone());
        }
    }
    state.uses = state.uses.wrapping_add(1);
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.palette_recent = state.recent.clone();
}

fn record(state: &mut State, command: &Command) -> bool {
    if command.arg.is_some() || command.id == "app.reload" {
        return false;
    }
    let count = match state
        .recent
        .iter()
        .position(|recent| recent.command == command.id)
    {
        Some(index) => state.recent.remove(index).count,
        None => 0,
    };
    state.recent.insert(
        0,
        CommandUse {
            command: command.id.clone(),
            count: count.saturating_add(1),
        },
    );
    state.recent.truncate(RECENT_LIMIT);
    state.uses = state.uses.wrapping_add(1);
    true
}

fn recency(recent: &[CommandUse]) -> impl Fn(&Entry) -> (std::cmp::Reverse<u32>, usize) + '_ {
    move |entry| {
        if let EntryAction::Command(command) = &entry.action
            && command.arg.is_none()
            && let Some(index) = recent.iter().position(|used| used.command == command.id)
        {
            return (std::cmp::Reverse(recent[index].count), index);
        }
        (std::cmp::Reverse(0), usize::MAX)
    }
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
}

pub fn commands() -> Vec<CommandSpec> {
    vec![CommandSpec::new("palette.open", "Command palette")]
}

pub fn captures_input(state: &State) -> bool {
    state.open
}

const UNLISTED: [&str; 7] = [
    "palette.open",
    "session.select",
    "project.select",
    "accounts.open",
    "composer.account",
    "session.name",
    "accounts.signIn",
];

#[derive(Clone, Debug)]
enum EntryAction {
    Command(Command),
    Project(ProjectId),
    Session(SessionId),
    Settings(&'static str),
}

impl EntryAction {
    fn command_id(&self) -> &str {
        match self {
            Self::Command(command) => &command.id,
            Self::Project(_) => "project.select",
            Self::Session(_) => "session.select",
            Self::Settings(_) => "settings.open",
        }
    }

    fn to_command(&self) -> Command {
        match self {
            Self::Command(command) => command.clone(),
            Self::Project(id) => Command::with_arg("project.select", id.to_string()),
            Self::Session(id) => Command::with_arg("session.select", id.to_string()),
            Self::Settings(page) => Command::with_arg("settings.open", *page),
        }
    }
}

#[derive(Clone, Debug)]
enum EntrySearch {
    None,
    Text(Arc<str>),
    /// Logically `"{detail} {label}"` without allocating a combined string.
    DetailAndLabel,
}

#[derive(Clone, Debug)]
struct Entry {
    label: CompactString,
    detail: Arc<str>,
    search: EntrySearch,
    action: EntryAction,
    order: usize,
}

impl Entry {
    fn command(&self) -> Command {
        self.action.to_command()
    }
}

#[derive(Clone, Debug)]
struct MatchList {
    entries: Arc<Vec<Entry>>,
    indices: Arc<Vec<usize>>,
}

impl MatchList {
    fn new(entries: Arc<Vec<Entry>>, indices: Vec<usize>) -> Self {
        Self {
            entries,
            indices: Arc::new(indices),
        }
    }

    fn len(&self) -> usize {
        self.indices.len()
    }

    fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    fn get(&self, index: usize) -> Option<&Entry> {
        self.indices.get(index).map(|index| &self.entries[*index])
    }

    fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.indices.iter().map(|index| &self.entries[*index])
    }
}

#[derive(Clone, Debug)]
struct EntryCache {
    commands: u64,
    sessions: u64,
    uses: u64,
    entries: Arc<Vec<Entry>>,
    query: String,
    fuzzy: bool,
    matches: MatchList,
}

fn position_ascii_case_insensitive_bytes(
    bytes: &[u8],
    query: &[u8],
    first_lower: u8,
    first_upper: u8,
) -> Option<usize> {
    let rest = &query[1..];
    let mut offset = 0;
    while let Some(found) = memchr::memchr2(first_lower, first_upper, &bytes[offset..]) {
        let at = offset + found;
        if bytes.len() - at < query.len() {
            return None;
        }
        if bytes[at + 1..at + query.len()].eq_ignore_ascii_case(rest) {
            return Some(at);
        }
        offset = at + 1;
    }
    None
}

fn position_ascii_case_insensitive_detail_and_label(
    detail: &str,
    label: &str,
    query: &[u8],
    first_lower: u8,
    first_upper: u8,
) -> Option<usize> {
    if let Some(pos) =
        position_ascii_case_insensitive_bytes(detail.as_bytes(), query, first_lower, first_upper)
    {
        return Some(pos);
    }
    let detail_bytes = detail.as_bytes();
    let label_bytes = label.as_bytes();
    let total_len = detail_bytes.len() + 1 + label_bytes.len();
    if query.len() > total_len {
        return None;
    }
    let min_start = detail_bytes.len().saturating_sub(query.len() - 1);
    let max_start = detail_bytes.len().min(total_len - query.len());
    for start in min_start..=max_start {
        let p_len = detail_bytes.len() - start;
        if query[p_len] == b' '
            && detail_bytes[start..].eq_ignore_ascii_case(&query[..p_len])
            && label_bytes[..query.len() - p_len - 1].eq_ignore_ascii_case(&query[p_len + 1..])
        {
            return Some(start);
        }
    }
    None
}

fn ascii_subsequence_in_parts(parts: &[&str], query: &[u8]) -> bool {
    let mut part = 0;
    let mut offset = 0;
    for &needle in query {
        let upper = needle.to_ascii_uppercase();
        loop {
            let Some(bytes) = parts.get(part).map(|text| text.as_bytes()) else {
                return false;
            };
            if let Some(found) = memchr::memchr2(needle, upper, &bytes[offset..]) {
                offset += found + 1;
                break;
            }
            part += 1;
            offset = 0;
        }
    }
    true
}

fn ascii_fuzzy_atoms_possible(parts: &[&str], query: &[u8]) -> bool {
    query
        .split(|byte| *byte == b' ')
        .filter(|atom| !atom.is_empty())
        .all(|atom| ascii_subsequence_in_parts(parts, atom))
}

fn ascii_fuzzy_possible(text: &str, query: &[u8]) -> bool {
    !text.is_ascii() || ascii_fuzzy_atoms_possible(&[text], query)
}

fn ascii_fuzzy_possible_detail_and_label(detail: &str, label: &str, query: &[u8]) -> bool {
    if !detail.is_ascii() || !label.is_ascii() {
        return true;
    }
    ascii_fuzzy_atoms_possible(&[detail, " ", label], query)
}

fn direct_rank(entry: &Entry, query: &[u8], first_lower: u8, first_upper: u8) -> Option<u32> {
    let positioned = |text: &str, base: u32| {
        position_ascii_case_insensitive_bytes(text.as_bytes(), query, first_lower, first_upper)
            .map(|position| base - position.min(999) as u32)
    };
    positioned(&entry.label, 5_000)
        .or_else(|| match &entry.search {
            EntrySearch::None => None,
            EntrySearch::Text(text) => positioned(text, 4_000),
            EntrySearch::DetailAndLabel => position_ascii_case_insensitive_detail_and_label(
                &entry.detail,
                &entry.label,
                query,
                first_lower,
                first_upper,
            )
            .map(|position| 4_000 - position.min(999) as u32),
        })
        .or_else(|| positioned(&entry.detail, 3_000))
        .or_else(|| positioned(entry.action.command_id(), 2_000))
}

fn matches(state: &State, registry: &Registry, model: &Model) -> MatchList {
    let command_revision = registry.revision();
    let session_revision = model.session_order_revision();
    let cached = state.entries.borrow().as_ref().and_then(|cache| {
        (cache.commands == command_revision && cache.sessions == session_revision).then(|| {
            (
                Arc::clone(&cache.entries),
                cache.query.clone(),
                cache.fuzzy,
                cache.matches.clone(),
            )
        })
    });
    if let Some((_, query, _, matches)) = cached.as_ref()
        && query == &state.query
        && state.entries.borrow().as_ref().map(|cache| cache.uses) == Some(state.uses)
    {
        return matches.clone();
    }

    let (entries, previous_query, previous_fuzzy, previous_matches) = if let Some(cached) = cached {
        cached
    } else {
        let empty_detail: Arc<str> = Arc::from("");
        let project_detail: Arc<str> = Arc::from("Project");
        let settings_detail: Arc<str> = Arc::from("Settings");
        let specs = registry.specs();
        let projects = model.projects_newest_first();
        let mut entries = Vec::with_capacity(
            specs.len() + projects.len() + model.sessions.len() + Page::ALL.len(),
        );
        for spec in specs
            .iter()
            .filter(|spec| spec.listed && !UNLISTED.contains(&spec.id.as_str()))
        {
            let order = entries.len();
            entries.push(Entry {
                label: spec.title.as_str().into(),
                detail: Arc::clone(&empty_detail),
                search: EntrySearch::None,
                action: EntryAction::Command(Command::new(&spec.id)),
                order,
            });
        }
        for project in projects {
            let order = entries.len();
            entries.push(Entry {
                search: EntrySearch::DetailAndLabel,
                label: project.name.as_str().into(),
                detail: Arc::clone(&project_detail),
                action: EntryAction::Project(project.id),
                order,
            });
        }
        model.visit_session_groups_matching(
            |_| true,
            |project, session_indices| {
                let detail: Arc<str> = Arc::from(format!("Session / {}", project.name));
                for &session_index in session_indices {
                    let session = model.session_at(session_index);
                    let tags = model.session_tags(session.id);
                    let note = model.session_note(session.id);
                    let (entry_detail, search) = if tags.is_empty() && note.is_none() {
                        (Arc::clone(&detail), EntrySearch::DetailAndLabel)
                    } else {
                        let meta = match (tags.is_empty(), note) {
                            (false, Some(note)) => {
                                format!("{}  ·  {note}", crate::model::format_tags(tags))
                            }
                            (false, None) => crate::model::format_tags(tags),
                            (true, Some(note)) => note.to_owned(),
                            (true, None) => unreachable!(),
                        };
                        let search = Arc::from(format!("{detail} {} {meta}", session.title));
                        let entry_detail = Arc::from(format!("{detail}  {meta}"));
                        (entry_detail, EntrySearch::Text(search))
                    };
                    let order = entries.len();
                    entries.push(Entry {
                        search,
                        label: session.title.as_str().into(),
                        detail: entry_detail,
                        action: EntryAction::Session(session.id),
                        order,
                    });
                }
            },
        );
        for page in Page::ALL.into_iter().filter(|page| *page != Page::Accounts) {
            let order = entries.len();
            entries.push(Entry {
                search: EntrySearch::DetailAndLabel,
                label: page.title().into(),
                detail: Arc::clone(&settings_detail),
                action: EntryAction::Settings(page.id()),
                order,
            });
        }
        let entries = Arc::new(entries);
        let matches = MatchList::new(Arc::clone(&entries), Vec::new());
        (entries, String::new(), true, matches)
    };
    if state.query.trim().is_empty() {
        let mut indices: Vec<usize> = (0..entries.len()).collect();
        if !state.recent.is_empty() {
            let boost = recency(&state.recent);
            indices.sort_by_cached_key(|index| boost(&entries[*index]));
        }
        let matches = MatchList::new(Arc::clone(&entries), indices);
        *state.entries.borrow_mut() = Some(EntryCache {
            commands: command_revision,
            sessions: session_revision,
            uses: state.uses,
            entries: Arc::clone(&entries),
            query: state.query.clone(),
            fuzzy: true,
            matches: matches.clone(),
        });
        return matches;
    }

    let pattern = Pattern::parse(&state.query, CaseMatching::Ignore, Normalization::Smart);
    let plain_fuzzy = state.query.is_ascii()
        && !state
            .query
            .bytes()
            .any(|byte| matches!(byte, b'!' | b'\'' | b'^' | b'$' | b'\\'));
    let incremental = plain_fuzzy
        && !previous_query.is_empty()
        && state.query.len() > previous_query.len()
        && state.query.starts_with(&previous_query);
    let query_bytes = state.query.as_bytes();
    let direct = plain_fuzzy && query_bytes.len() >= 2;
    let small = entries.len() <= u32::MAX as usize;
    let (mut keys, mut matches): (Vec<u64>, Vec<(u32, usize)>) = if direct {
        let first_lower = query_bytes[0].to_ascii_lowercase();
        let first_upper = query_bytes[0].to_ascii_uppercase();
        if small {
            let keys = if incremental {
                previous_matches
                    .iter()
                    .filter_map(|entry| {
                        direct_rank(entry, query_bytes, first_lower, first_upper)
                            .map(|rank| packed_key(rank, entry.order))
                    })
                    .collect()
            } else {
                entries
                    .iter()
                    .filter_map(|entry| {
                        direct_rank(entry, query_bytes, first_lower, first_upper)
                            .map(|rank| packed_key(rank, entry.order))
                    })
                    .collect()
            };
            (keys, Vec::new())
        } else {
            let matches = if incremental {
                previous_matches
                    .iter()
                    .filter_map(|entry| {
                        direct_rank(entry, query_bytes, first_lower, first_upper)
                            .map(|rank| (rank, entry.order))
                    })
                    .collect()
            } else {
                entries
                    .iter()
                    .filter_map(|entry| {
                        direct_rank(entry, query_bytes, first_lower, first_upper)
                            .map(|rank| (rank, entry.order))
                    })
                    .collect()
            };
            (Vec::new(), matches)
        }
    } else {
        (Vec::new(), Vec::new())
    };
    let mut fuzzy = false;
    if keys.is_empty() && matches.is_empty() {
        fuzzy = true;
        let query_lower: Vec<u8> = state
            .query
            .bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .collect();
        let score = |entry: &Entry, matcher: &mut Matcher, chars: &mut Vec<char>| {
            let score_text = |text: &str, matcher: &mut Matcher, chars: &mut Vec<char>| {
                (!plain_fuzzy || ascii_fuzzy_possible(text, &query_lower))
                    .then(|| pattern.score(Utf32Str::new(text, chars), matcher))
                    .flatten()
            };
            let rank = score_text(&entry.label, matcher, chars)
                .or_else(|| score_text(entry.action.command_id(), matcher, chars))
                .or_else(|| match &entry.search {
                    EntrySearch::None => None,
                    EntrySearch::Text(text) => score_text(text, matcher, chars),
                    EntrySearch::DetailAndLabel => {
                        if plain_fuzzy
                            && !ascii_fuzzy_possible_detail_and_label(
                                &entry.detail,
                                &entry.label,
                                &query_lower,
                            )
                        {
                            return None;
                        }
                        chars.clear();
                        chars.extend(entry.detail.chars());
                        chars.push(' ');
                        chars.extend(entry.label.chars());
                        pattern.score(Utf32Str::Unicode(chars), matcher)
                    }
                })?;
            Some((rank, entry.order))
        };
        let scored: Vec<(u32, usize)> = if incremental && previous_fuzzy {
            if previous_matches.len() >= 512 {
                previous_matches
                    .indices
                    .par_iter()
                    .map_init(
                        || (Matcher::new(nucleo_matcher::Config::DEFAULT), Vec::new()),
                        |(matcher, chars), index| score(&entries[*index], matcher, chars),
                    )
                    .flatten()
                    .collect()
            } else {
                let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
                let mut chars = Vec::new();
                previous_matches
                    .iter()
                    .filter_map(|entry| score(entry, &mut matcher, &mut chars))
                    .collect()
            }
        } else if entries.len() >= 512 {
            entries
                .par_iter()
                .map_init(
                    || (Matcher::new(nucleo_matcher::Config::DEFAULT), Vec::new()),
                    |(matcher, chars), entry| score(entry, matcher, chars),
                )
                .flatten()
                .collect()
        } else {
            let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
            let mut chars = Vec::new();
            entries
                .iter()
                .filter_map(|entry| score(entry, &mut matcher, &mut chars))
                .collect()
        };
        if small {
            keys = scored
                .into_iter()
                .map(|(rank, order)| packed_key(rank, order))
                .collect();
        } else {
            matches = scored;
        }
    }
    let orders: Vec<usize> = if small {
        keys.sort_unstable();
        if state.recent.is_empty() {
            keys.into_iter().map(unpacked_order).collect()
        } else {
            let boost = recency(&state.recent);
            let mut matches: Vec<(u32, usize)> = keys
                .into_iter()
                .map(|key| (u32::MAX - (key >> 32) as u32, unpacked_order(key)))
                .collect();
            matches.sort_by_cached_key(|(rank, order)| {
                (std::cmp::Reverse(*rank), boost(&entries[*order]), *order)
            });
            matches.into_iter().map(|(_, order)| order).collect()
        }
    } else {
        if state.recent.is_empty() {
            matches.sort_by_key(|(rank, order)| (std::cmp::Reverse(*rank), *order));
        } else {
            let boost = recency(&state.recent);
            matches.sort_by_cached_key(|(rank, order)| {
                (std::cmp::Reverse(*rank), boost(&entries[*order]), *order)
            });
        }
        matches.into_iter().map(|(_, order)| order).collect()
    };
    let matches = MatchList::new(Arc::clone(&entries), orders);
    *state.entries.borrow_mut() = Some(EntryCache {
        commands: command_revision,
        sessions: session_revision,
        uses: state.uses,
        entries,
        query: state.query.clone(),
        fuzzy,
        matches: matches.clone(),
    });
    matches
}

fn packed_key(rank: u32, order: usize) -> u64 {
    (u64::from(u32::MAX - rank) << 32)
        | u64::from(u32::try_from(order).expect("palette order fits in u32"))
}

fn unpacked_order(key: u64) -> usize {
    (key & u64::from(u32::MAX)) as usize
}

fn bounds(area: Rect, count: usize) -> Rect {
    ui::centered(area, 70, count.clamp(1, 12) as u16 + 3)
}

fn first_visible(selected: usize, count: usize, inner: Rect) -> usize {
    selected
        .min(count.saturating_sub(1))
        .saturating_add(1)
        .saturating_sub(usize::from(inner.height.saturating_sub(1)))
}

fn choose(state: &mut State, entries: MatchList, index: usize) -> Vec<Action> {
    let Some(entry) = entries.get(index) else {
        return Vec::new();
    };
    state.open = false;
    let command = entry.command();
    if record(state, &command) {
        vec![Action::Effect(Effect::SavePrefs), Action::Command(command)]
    } else {
        vec![Action::Command(command)]
    }
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) if command.id == "palette.open" => {
            state.open = true;
            state.query.clear();
            state.selected = 0;
        }
        Msg::Command(_) => {}
        Msg::Mouse(mouse) if mouse.kind == MouseEventKind::Down(MouseButton::Left) => {
            let entries = matches(state, cx.commands, cx.model);
            let panel = bounds(cx.layout.area, entries.len());
            if !ui::contains(panel, mouse.column, mouse.row) {
                state.open = false;
            } else {
                let inner = panel.inner(Margin::new(1, 1));
                if ui::contains(inner, mouse.column, mouse.row) && mouse.row > inner.y {
                    let first = first_visible(state.selected, entries.len(), inner);
                    return choose(state, entries, first + usize::from(mouse.row - inner.y - 1));
                }
            }
        }
        Msg::Mouse(_) => {}
        Msg::Paste(text) => {
            state.query.extend(text.chars().filter(|c| !c.is_control()));
            state.selected = 0;
        }
        Msg::Key(key) => match key.code {
            KeyCode::Esc => state.open = false,
            KeyCode::Down => {
                let last = matches(state, cx.commands, cx.model)
                    .len()
                    .saturating_sub(1);
                state.selected = (state.selected + 1).min(last);
            }
            KeyCode::Up => state.selected = state.selected.saturating_sub(1),
            KeyCode::Enter => {
                let entries = matches(state, cx.commands, cx.model);
                let index = state.selected.min(entries.len().saturating_sub(1));
                return choose(state, entries, index);
            }
            KeyCode::Backspace => {
                state.query.pop();
                state.selected = 0;
            }
            KeyCode::Char(c)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                state.query.push(c);
                state.selected = 0;
            }
            _ => {}
        },
    }
    Vec::new()
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    if !state.open {
        return;
    }
    let found = matches(state, cx.commands, cx.model);
    let Some(inner) = ui::panel(bounds(area, found.len()), buf, "Commands", cx.theme) else {
        return;
    };
    buf.set_stringn(
        inner.x,
        inner.y,
        format!("> {}_", state.query),
        inner.width as usize,
        cx.theme.fg(Role::Text),
    );
    if found.is_empty() && inner.height > 1 {
        buf.set_stringn(
            inner.x,
            inner.y + 1,
            " No results",
            inner.width as usize,
            cx.theme.fg(Role::TextMuted),
        );
    }
    let first = first_visible(state.selected, found.len(), inner);
    let selected = state.selected.min(found.len().saturating_sub(1));
    for (index, (row, entry)) in (inner.y + 1..inner.bottom())
        .zip(found.iter().skip(first))
        .enumerate()
    {
        let style = if first + index == selected {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(inner.x, row, inner.width, 1), style);
        let hint = if !entry.detail.is_empty() {
            Cow::Borrowed(entry.detail.as_ref())
        } else {
            Cow::Owned(
                cx.keymap
                    .key_for(entry.action.command_id())
                    .map_or_else(String::new, |key| key.to_string()),
            )
        };
        let hint_width = unicode_width::UnicodeWidthStr::width(hint.as_ref());
        let width = usize::from(inner.width);
        let show_hint = hint_width > 0 && hint_width + 4 < width;
        let label_width = if show_hint {
            width - hint_width - 2
        } else {
            width
        };
        buf.set_stringn(
            inner.x,
            row,
            format!(" {}", entry.label),
            label_width,
            style,
        );
        if show_hint {
            let x = inner.right() - hint_width as u16 - 1;
            buf.set_stringn(
                x,
                row,
                hint,
                hint_width,
                style.fg(cx.theme.color(Role::TextMuted)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Entry, EntrySearch, RECENT_LIMIT, State, ascii_fuzzy_possible_detail_and_label, matches,
    };
    use crate::app::{Action, AppState, Effect, update};
    use crate::commands::Registry;
    use crate::prefs::{CommandUse, Prefs};
    use crate::testing::{booted, booted_with_prefs, press, render, type_text};
    use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
    use nucleo_matcher::{Matcher, Utf32Str};
    use std::collections::HashSet;
    use std::sync::Arc;

    const VERSION: &str = "Show Hyperlattice version and feature summary";
    const HELP: &str = "Help: show keyboard shortcuts";

    fn run_from_palette(state: &mut AppState, query: &str) {
        press(state, "ctrl+p");
        type_text(state, query);
        press(state, "enter");
        press(state, "esc");
    }

    fn first_result(state: &mut AppState, query: &str) -> String {
        press(state, "ctrl+p");
        type_text(state, query);
        let screen = render(state);
        press(state, "esc");
        let mut lines = screen.lines().skip_while(|line| !line.contains("> "));
        lines.next();
        lines.next().unwrap().to_owned()
    }

    #[test]
    fn recent_commands_rank_first_among_equal_matches() {
        let mut state = booted(100, 30);
        assert!(!first_result(&mut state, "").contains(VERSION));
        assert!(!first_result(&mut state, "session:").contains("Session: open a side chat"));
        run_from_palette(&mut state, VERSION);
        assert!(first_result(&mut state, "").contains(VERSION));
        run_from_palette(&mut state, "Session: open a side chat");
        assert!(first_result(&mut state, "session:").contains("Session: open a side chat"));
        assert!(first_result(&mut state, "").contains("Session: open a side chat"));
        run_from_palette(&mut state, VERSION);
        run_from_palette(&mut state, "Session: open a side chat");
        run_from_palette(&mut state, VERSION);
        assert!(first_result(&mut state, "").contains(VERSION));
    }

    #[test]
    fn command_recency_is_saved_before_quit_and_left_alone_by_reload() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+p");
        type_text(&mut state, "Reload keybindings");
        assert_eq!(press(&mut state, "enter"), vec![Effect::ReloadConfig]);
        assert!(state.prefs().palette_recent.is_empty());
        press(&mut state, "ctrl+p");
        type_text(&mut state, "Quit Hyperlattice");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::SavePrefs, Effect::Quit]
        );
        assert_eq!(state.prefs().palette_recent[0].command, "app.quit");
    }

    #[test]
    fn direct_matches_stay_ahead_of_recent_commands() {
        let mut state = booted(100, 30);
        for _ in 0..5 {
            run_from_palette(&mut state, HELP);
        }
        assert!(first_result(&mut state, "").contains(HELP));
        assert!(first_result(&mut state, "show").contains(VERSION));
        assert!(first_result(&mut state, "quit").contains("Quit Hyperlattice"));
    }

    #[test]
    fn command_recency_survives_a_restart_and_a_reload() {
        let mut state = booted(100, 30);
        run_from_palette(&mut state, VERSION);
        let path =
            std::env::temp_dir().join(format!("hl-palette-{}.toml", hl_core::SessionId::random()));
        state.prefs().save(&path).unwrap();
        let prefs = Prefs::load(&path);
        std::fs::remove_file(&path).unwrap();
        let mut restarted = booted_with_prefs(100, 30, prefs.clone());
        assert!(first_result(&mut restarted, "").contains(VERSION));

        let mut reloaded = booted(100, 30);
        let (keymap, theme, themes) = (
            reloaded.keymap.clone(),
            reloaded.theme.clone(),
            reloaded.themes.clone(),
        );
        update(
            &mut reloaded,
            Action::ConfigReloaded {
                keymap,
                theme,
                themes,
                prefs: Box::new(prefs),
            },
        );
        assert!(first_result(&mut reloaded, "").contains(VERSION));
    }

    #[test]
    fn stored_command_recency_stays_bounded_and_unique() {
        let mut prefs = Prefs::default();
        for index in 0..RECENT_LIMIT * 2 {
            for _ in 0..2 {
                prefs.palette_recent.push(CommandUse {
                    command: format!("custom.command{index}"),
                    count: 1,
                });
            }
        }
        let mut state = booted_with_prefs(100, 30, prefs);
        assert_eq!(state.prefs().palette_recent.len(), RECENT_LIMIT);
        run_from_palette(&mut state, VERSION);
        run_from_palette(&mut state, VERSION);
        let recent = state.prefs().palette_recent;
        assert_eq!(recent.len(), RECENT_LIMIT);
        assert_eq!(recent[0].count, 2);
        let unique: HashSet<_> = recent.iter().map(|used| &used.command).collect();
        assert_eq!(unique.len(), RECENT_LIMIT);
    }

    #[test]
    fn command_recency_never_stores_typed_text_or_arguments() {
        let mut state = booted(100, 30);
        type_text(&mut state, "my private prompt draft");
        run_from_palette(&mut state, "show hyperlattice version");
        run_from_palette(&mut state, "rfctdb");
        run_from_palette(&mut state, "settings theme");
        let prefs = state.prefs();
        let commands: Vec<_> = prefs
            .palette_recent
            .iter()
            .map(|used| used.command.as_str())
            .collect();
        assert_eq!(commands, ["app.changelog"]);
        let text = toml::to_string(&prefs).unwrap();
        for leaked in [
            "private prompt",
            "show hyperlattice",
            "rfctdb",
            "settings theme",
        ] {
            assert!(!text.contains(leaked), "{leaked}");
        }
    }

    #[test]
    fn an_extended_query_matches_a_fresh_query() {
        let state = booted(100, 30);
        let registry = Registry::builtin();
        let mut typed = State {
            query: "!git".into(),
            ..State::default()
        };
        let _ = matches(&typed, &registry, &state.model);
        typed.query = "!github".into();
        let typed: Vec<_> = matches(&typed, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        let fresh = State {
            query: "!github".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        assert_eq!(typed, fresh);
    }

    #[test]
    fn direct_then_fuzzy_extension_matches_a_fresh_query() {
        let state = booted(100, 30);
        let registry = Registry::builtin();
        let mut typed = State {
            query: " & a".into(),
            ..State::default()
        };
        let _ = matches(&typed, &registry, &state.model);
        typed.query = " & ae".into();
        let typed: Vec<_> = matches(&typed, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        let fresh = State {
            query: " & ae".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        assert!(!fresh.is_empty());
        assert_eq!(typed, fresh);
    }

    #[test]
    fn unicode_typed_queries_match_fresh_queries() {
        let mut state = booted(100, 30);
        let session = state.model.sessions().next().unwrap().id;
        let mut renamed = state.model.session(session).unwrap().clone();
        renamed.title = "café-κόσμος-v2-κόσμος".into();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(renamed));
        let registry = Registry::builtin();
        let mut typed = State::default();
        for c in "café-κόσμος-v2-κόσμος".chars() {
            typed.query.push(c);
            let _ = matches(&typed, &registry, &state.model);
        }
        let typed: Vec<_> = matches(&typed, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        let fresh = State {
            query: "café-κόσμος-v2-κόσμος".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        assert_eq!(typed, fresh);
    }

    #[test]
    fn a_plain_extended_query_matches_a_fresh_query() {
        let state = booted(100, 30);
        let registry = Registry::builtin();
        let mut typed = State {
            query: "sess".into(),
            ..State::default()
        };
        let _ = matches(&typed, &registry, &state.model);
        typed.query = "session".into();
        let typed: Vec<_> = matches(&typed, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        let fresh = State {
            query: "session".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command()))
            .collect();
        assert_eq!(typed, fresh);
    }

    #[test]
    fn direct_matches_equal_fresh_query_results() {
        let mut state = booted(100, 30);
        let account = state.model.accounts[0].id;
        let project = state.model.projects().next().unwrap().id;
        let now = chrono::Utc::now();
        let sessions = (0..600u128)
            .map(|i| hl_core::SessionMeta {
                id: hl_core::SessionId::from_u128(i + 10_000),
                account,
                project,
                title: format!("session-{i}"),
                cwd: std::path::PathBuf::from("/tmp"),
                branch: None,
                updated_at: now,
                archived: false,
                worktree: false,
                parent: None,
            })
            .collect();
        state
            .model
            .apply(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
                accounts: state.model.accounts.clone(),
                projects: state.model.projects().cloned().collect(),
                sessions,
                usage: state.model.usage.clone().into_iter().collect(),
                capabilities: state.model.capabilities.clone().into_iter().collect(),
                turn_queues: Vec::new(),
                workspace: state.model.workspace,
                configs: Vec::new(),
                archive_order: Vec::new(),
            }));
        let registry = Registry::builtin();
        let mut typed = State {
            query: "sess".into(),
            ..State::default()
        };
        let _ = matches(&typed, &registry, &state.model);
        typed.query = "session".into();
        let typed: Vec<_> = matches(&typed, &registry, &state.model)
            .iter()
            .map(|entry| entry.command())
            .collect();
        let fresh = State {
            query: "session".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| entry.command())
            .collect();
        assert!(fresh.len() >= 600);
        assert_eq!(typed, fresh);
    }

    #[test]
    fn fuzzy_prefilter_preserves_unfiltered_nucleo_results() {
        fn unfiltered_orders(entries: &[Entry], query: &str) -> Vec<usize> {
            let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
            let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
            let mut chars = Vec::new();
            let mut scored: Vec<(u32, usize)> = entries
                .iter()
                .filter_map(|entry| {
                    let rank = pattern
                        .score(Utf32Str::new(&entry.label, &mut chars), &mut matcher)
                        .or_else(|| {
                            pattern.score(
                                Utf32Str::new(entry.action.command_id(), &mut chars),
                                &mut matcher,
                            )
                        })
                        .or_else(|| match &entry.search {
                            EntrySearch::None => None,
                            EntrySearch::Text(text) => {
                                pattern.score(Utf32Str::new(text, &mut chars), &mut matcher)
                            }
                            EntrySearch::DetailAndLabel => {
                                chars.clear();
                                chars.extend(entry.detail.chars());
                                chars.push(' ');
                                chars.extend(entry.label.chars());
                                pattern.score(Utf32Str::Unicode(&chars), &mut matcher)
                            }
                        })?;
                    Some((rank, entry.order))
                })
                .collect();
            scored.sort_by_key(|(rank, order)| (std::cmp::Reverse(*rank), *order));
            scored.into_iter().map(|(_, order)| order).collect()
        }

        let mut state = booted(100, 30);
        let sessions: Vec<_> = state
            .model
            .sessions()
            .take(4)
            .map(|session| session.id)
            .collect();
        for (session, title) in sessions.into_iter().zip([
            "quick zero xenon",
            "x zero quick",
            "qüzero xenon",
            "Fix Login Retries",
        ]) {
            let mut renamed = state.model.session(session).unwrap().clone();
            renamed.title = title.into();
            state
                .model
                .apply(hl_core::EngineEvent::SessionUpserted(renamed));
        }
        let account = state.model.accounts[0].id;
        let project = state.model.projects().next().unwrap().id;
        for index in 0..600u128 {
            let title = match index % 97 {
                0 => "fix login retries".into(),
                1 => "refactor database indexes".into(),
                2 => "proxy settings worker 12".into(),
                3 => "quality xylophone 9".into(),
                _ => format!("fuzzy fixture {index}"),
            };
            state.model.apply(hl_core::EngineEvent::SessionUpserted(
                hl_core::SessionMeta {
                    id: hl_core::SessionId::from_u128(index + 100_000),
                    account,
                    project,
                    title,
                    cwd: std::path::PathBuf::from("/tmp"),
                    branch: None,
                    updated_at: crate::testing::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                },
            ));
        }
        let registry = Registry::builtin();
        for query in [
            "qzx xen", "QZX Xen", "fxlgn", "rfctr db", "zzq", "qx 9", "prstw 12", "flr",
        ] {
            let palette = State {
                query: query.into(),
                ..State::default()
            };
            let actual: Vec<_> = matches(&palette, &registry, &state.model)
                .indices
                .as_ref()
                .clone();
            let cache = palette.entries.borrow();
            let entries = &cache.as_ref().unwrap().entries;
            assert_eq!(actual, unfiltered_orders(entries, query), "query {query:?}");
        }
    }

    #[test]
    fn fuzzy_prefilter_allows_independent_multiword_atoms() {
        assert!(ascii_fuzzy_possible_detail_and_label(
            "Usage: open accounts and usage",
            "Session: open accounts",
            b"accounts usage"
        ));
        assert!(!ascii_fuzzy_possible_detail_and_label(
            "Usage: open accounts and usage",
            "Session: open accounts",
            "accounts zebra".as_bytes()
        ));
    }

    #[test]
    fn every_palette_entry_is_a_distinct_action_with_a_distinct_label() {
        let state = booted(100, 30);
        let entries = matches(&State::default(), &Registry::builtin(), &state.model);
        let mut labels = HashSet::new();
        let mut commands = HashSet::new();
        for entry in entries.iter() {
            assert!(labels.insert(entry.label.clone()), "{}", entry.label);
            assert!(commands.insert(entry.command()), "{}", entry.label);
        }
        let account_screens = entries
            .iter()
            .filter(|entry| {
                let command = entry.command();
                matches!(
                    (command.id.as_str(), command.arg.as_deref()),
                    ("usage.open" | "accounts.open", _)
                        | ("accounts.signIn", None)
                        | ("settings.open", Some("accounts"))
                )
            })
            .count();
        assert_eq!(account_screens, 1);
    }

    #[test]
    fn the_palette_hides_aliases_and_internal_overlay_commands() {
        let mut state = booted(100, 30);
        for title in [
            "Settings: close",
            "Settings: apply the selected option",
            "Help: close the shortcuts",
            "Accounts: open the account manager",
            "Accounts: connect the selected account",
            "Composer: switch active account",
            "Session: view or set session display name",
        ] {
            press(&mut state, "ctrl+p");
            type_text(&mut state, title);
            assert_eq!(render(&state).matches(title).count(), 1, "{title}");
            press(&mut state, "esc");
        }
        press(&mut state, "ctrl+p");
        type_text(&mut state, "accounts usage");
        let screen = render(&state);
        assert!(screen.contains("Usage: open accounts and usage"));
        press(&mut state, "enter");
        assert!(render(&state).contains("╭ Accounts & usage"));
    }

    #[test]
    fn the_palette_finds_sessions_projects_and_settings() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+p");
        type_text(&mut state, "rfctdb");
        assert!(
            render(&state)
                .lines()
                .any(|line| line.contains("refactor-db") && line.contains("Session / api"))
        );
        press(&mut state, "enter");
        assert!(
            render(&state)
                .lines()
                .next()
                .unwrap()
                .contains("refactor-db")
        );

        press(&mut state, "ctrl+p");
        type_text(&mut state, "project api");
        press(&mut state, "enter");
        assert!(
            render(&state)
                .lines()
                .next()
                .unwrap()
                .contains("fix-auth-bug")
        );

        press(&mut state, "ctrl+p");
        type_text(&mut state, "settings theme");
        press(&mut state, "enter");
        assert!(render(&state).lines().next().unwrap().contains(" Theme "));

        press(&mut state, "esc");
        press(&mut state, "ctrl+p");
        type_text(&mut state, "default account");
        press(&mut state, "enter");
        assert!(
            render(&state)
                .lines()
                .next()
                .unwrap()
                .contains(" Default account ")
        );
    }
    #[test]
    fn reopening_the_palette_reuses_its_entry_cache() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+p");
        let _ = render(&state);
        let first = {
            let cache = state.palette.entries.borrow();
            Arc::clone(&cache.as_ref().expect("cache").entries)
        };
        press(&mut state, "esc");
        press(&mut state, "ctrl+p");
        let _ = render(&state);
        let second = {
            let cache = state.palette.entries.borrow();
            Arc::clone(&cache.as_ref().expect("cache").entries)
        };
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn reopening_the_palette_reflects_new_use_and_session_changes() {
        let mut state = booted(100, 30);
        assert!(first_result(&mut state, "").contains("Quit Hyperlattice"));
        run_from_palette(&mut state, VERSION);
        assert!(first_result(&mut state, "").contains(VERSION));

        let session = state.model.sessions().next().unwrap().id;
        let mut renamed = state.model.session(session).unwrap().clone();
        renamed.title = "palette-reopen-probe".into();
        renamed.updated_at = chrono::Utc::now();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(renamed));
        assert!(first_result(&mut state, "palette-reopen-probe").contains("palette-reopen-probe"));
    }

    #[test]
    fn palette_entries_refresh_after_session_upserts() {
        let mut state = booted(100, 30);
        press(&mut state, "ctrl+p");
        type_text(&mut state, "palette-cache-probe");
        let _ = render(&state);
        let session = state.model.sessions().next().unwrap().id;
        let mut renamed = state.model.session(session).unwrap().clone();
        renamed.title = "palette-cache-probe".into();
        renamed.updated_at = chrono::Utc::now();
        state
            .model
            .apply(hl_core::EngineEvent::SessionUpserted(renamed));

        assert!(render(&state).contains("palette-cache-probe"));
    }

    #[test]
    fn palette_shows_and_matches_session_tags() {
        let mut state = booted(120, 30);
        let target = state
            .model
            .sessions()
            .find(|session| session.title == "pricing-table")
            .unwrap()
            .id;
        assert!(state.model.add_tag(target, "billing".into()));

        press(&mut state, "ctrl+p");
        type_text(&mut state, "#billing");
        let screen = render(&state);
        assert!(screen.contains("pricing-table"), "{screen}");
        assert!(screen.contains("#billing"), "{screen}");

        press(&mut state, "enter");
        assert_eq!(state.model.active, Some(target));
    }
}

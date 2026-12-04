use crate::app::{Action, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec, Registry};
use crate::model::Model;
use crate::settings::Page;
use crate::theme::Role;
use crate::ui;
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
struct Entry {
    label: String,
    detail: Arc<str>,
    search: Option<Arc<str>>,
    command: Command,
    order: usize,
}

#[derive(Clone, Debug)]
struct MatchList {
    entries: Arc<Vec<Arc<Entry>>>,
    indices: Arc<Vec<usize>>,
}

impl MatchList {
    fn new(entries: Arc<Vec<Arc<Entry>>>, indices: Vec<usize>) -> Self {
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

    fn get(&self, index: usize) -> Option<&Arc<Entry>> {
        self.indices.get(index).map(|index| &self.entries[*index])
    }

    fn iter(&self) -> impl Iterator<Item = &Arc<Entry>> {
        self.indices.iter().map(|index| &self.entries[*index])
    }
}

#[derive(Clone, Debug)]
struct EntryCache {
    commands: u64,
    sessions: u64,
    entries: Arc<Vec<Arc<Entry>>>,
    query: String,
    fuzzy: bool,
    matches: MatchList,
}

fn position_ascii_case_insensitive(text: &str, query: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let query = query.as_bytes();
    let (&first, rest) = query.split_first()?;
    let mut offset = 0;
    while let Some(found) = memchr::memchr2(
        first.to_ascii_lowercase(),
        first.to_ascii_uppercase(),
        &bytes[offset..],
    ) {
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

fn direct_rank(entry: &Entry, query: &str) -> Option<u32> {
    let positioned = |text: &str, base: u32| {
        position_ascii_case_insensitive(text, query).map(|position| base - position.min(999) as u32)
    };
    positioned(&entry.label, 5_000)
        .or_else(|| {
            entry
                .search
                .as_deref()
                .and_then(|text| positioned(text, 4_000))
        })
        .or_else(|| positioned(&entry.detail, 3_000))
        .or_else(|| positioned(&entry.command.id, 2_000))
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
    {
        return matches.clone();
    }

    let (entries, previous_query, previous_fuzzy, previous_matches) = if let Some(cached) = cached {
        cached
    } else {
        let empty_detail: Arc<str> = Arc::from("");
        let project_detail: Arc<str> = Arc::from("Project");
        let settings_detail: Arc<str> = Arc::from("Settings");
        let commands = registry
            .specs()
            .iter()
            .filter(|spec| spec.listed && !UNLISTED.contains(&spec.id.as_str()))
            .map(|spec| Entry {
                label: spec.title.clone(),
                detail: Arc::clone(&empty_detail),
                search: None,
                command: Command::new(&spec.id),
                order: 0,
            });
        let projects = model
            .projects_newest_first()
            .into_iter()
            .map(|project| Entry {
                search: Some(Arc::from(format!("Project {}", project.name))),
                label: project.name.clone(),
                detail: Arc::clone(&project_detail),
                command: Command::with_arg("project.select", project.id.to_string()),
                order: 0,
            });
        let sessions = model
            .sessions_by_project_newest_first()
            .into_iter()
            .flat_map(|(project, sessions)| {
                let detail: Arc<str> = Arc::from(format!("Session / {}", project.name));
                let search_prefix = format!("Session / {} ", project.name);
                sessions.into_iter().map(move |session| Entry {
                    search: Some(Arc::from(format!("{}{}", search_prefix, session.title))),
                    label: session.title.clone(),
                    detail: Arc::clone(&detail),
                    command: Command::with_arg("session.select", session.id.to_string()),
                    order: 0,
                })
            });
        let settings = Page::ALL
            .into_iter()
            .filter(|page| *page != Page::Accounts)
            .map(|page| Entry {
                search: Some(Arc::from(format!("Settings {}", page.title()))),
                label: page.title().into(),
                detail: Arc::clone(&settings_detail),
                command: Command::with_arg("settings.open", page.id()),
                order: 0,
            });
        let entries: Vec<_> = commands
            .chain(projects)
            .chain(sessions)
            .chain(settings)
            .enumerate()
            .map(|(order, mut entry)| {
                entry.order = order;
                Arc::new(entry)
            })
            .collect();
        let entries = Arc::new(entries);
        let matches = MatchList::new(Arc::clone(&entries), Vec::new());
        (entries, String::new(), true, matches)
    };
    if state.query.trim().is_empty() {
        let matches = MatchList::new(Arc::clone(&entries), (0..entries.len()).collect());
        *state.entries.borrow_mut() = Some(EntryCache {
            commands: command_revision,
            sessions: session_revision,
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
    let identity;
    let base = if incremental {
        &previous_matches
    } else {
        identity = MatchList::new(Arc::clone(&entries), (0..entries.len()).collect());
        &identity
    };
    let query = state.query.clone();
    let direct = plain_fuzzy && query.len() >= 2;
    let small = entries.len() <= u32::MAX as usize;
    let mut keys: Vec<u64> = if direct && small {
        base.iter()
            .filter_map(|entry| {
                direct_rank(entry, &query).map(|rank| packed_key(rank, entry.order))
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut matches: Vec<(u32, usize)> = if direct && !small {
        base.iter()
            .filter_map(|entry| direct_rank(entry, &query).map(|rank| (rank, entry.order)))
            .collect()
    } else {
        Vec::new()
    };
    let mut fuzzy = false;
    if keys.is_empty() && matches.is_empty() {
        fuzzy = true;
        let score = |entry: &Arc<Entry>, matcher: &mut Matcher, chars: &mut Vec<char>| {
            let mut score = |text: &str| pattern.score(Utf32Str::new(text, chars), matcher);
            let rank = score(&entry.label)
                .or_else(|| score(&entry.command.id))
                .or_else(|| entry.search.as_deref().and_then(score))?;
            Some((rank, entry.order))
        };
        let fuzzy_identity;
        let fuzzy_base = if incremental && previous_fuzzy {
            base
        } else {
            fuzzy_identity = MatchList::new(Arc::clone(&entries), (0..entries.len()).collect());
            &fuzzy_identity
        };
        let scored: Vec<(u32, usize)> = if fuzzy_base.len() >= 512 {
            fuzzy_base
                .indices
                .par_iter()
                .map_init(
                    || (Matcher::new(nucleo_matcher::Config::DEFAULT), Vec::new()),
                    |(matcher, chars), index| score(&fuzzy_base.entries[*index], matcher, chars),
                )
                .flatten()
                .collect()
        } else {
            let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
            let mut chars = Vec::new();
            fuzzy_base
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
        keys.into_iter().map(unpacked_order).collect()
    } else {
        matches.sort_by_key(|(rank, order)| (std::cmp::Reverse(*rank), *order));
        matches.into_iter().map(|(_, order)| order).collect()
    };
    let matches = MatchList::new(Arc::clone(&entries), orders);
    *state.entries.borrow_mut() = Some(EntryCache {
        commands: command_revision,
        sessions: session_revision,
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
    vec![Action::Command(entry.command.clone())]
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
                    .key_for(&entry.command.id)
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
    use super::{State, matches};
    use crate::commands::Registry;
    use crate::testing::{booted, press, render, type_text};
    use std::collections::HashSet;
    use std::sync::Arc;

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
            .map(|entry| (entry.label.clone(), entry.command.clone()))
            .collect();
        let fresh = State {
            query: "!github".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command.clone()))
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
            .map(|entry| (entry.label.clone(), entry.command.clone()))
            .collect();
        let fresh = State {
            query: " & ae".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command.clone()))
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
            .map(|entry| (entry.label.clone(), entry.command.clone()))
            .collect();
        let fresh = State {
            query: "café-κόσμος-v2-κόσμος".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command.clone()))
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
            .map(|entry| (entry.label.clone(), entry.command.clone()))
            .collect();
        let fresh = State {
            query: "session".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| (entry.label.clone(), entry.command.clone()))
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
                workspace: state.model.workspace,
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
            .map(|entry| entry.command.clone())
            .collect();
        let fresh = State {
            query: "session".into(),
            ..State::default()
        };
        let fresh: Vec<_> = matches(&fresh, &registry, &state.model)
            .iter()
            .map(|entry| entry.command.clone())
            .collect();
        assert!(fresh.len() >= 600);
        assert_eq!(typed, fresh);
    }

    #[test]
    fn every_palette_entry_is_a_distinct_action_with_a_distinct_label() {
        let state = booted(100, 30);
        let entries = matches(&State::default(), &Registry::builtin(), &state.model);
        let mut labels = HashSet::new();
        let mut commands = HashSet::new();
        for entry in entries.iter() {
            assert!(labels.insert(entry.label.clone()), "{}", entry.label);
            assert!(commands.insert(entry.command.clone()), "{}", entry.label);
        }
        let account_screens = entries
            .iter()
            .filter(|entry| {
                matches!(
                    (entry.command.id.as_str(), entry.command.arg.as_deref()),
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
}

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
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug, Default)]
pub struct State {
    open: bool,
    query: String,
    selected: usize,
    entries: EntryCache,
    matches: RefCell<Option<(MatchKey, SharedEntries)>>,
}

#[derive(Clone, Debug, PartialEq)]
struct EntryKey {
    commands: u64,
    sessions: u64,
    session_count: usize,
    project_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
struct MatchKey {
    query: String,
    commands: u64,
    sessions: u64,
    session_count: usize,
    project_count: usize,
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
    detail: String,
    command: Command,
    ordinal: usize,
}

type SharedEntries = Rc<Vec<Rc<Entry>>>;
type EntryCache = RefCell<Option<(EntryKey, SharedEntries)>>;

fn compute_entries(registry: &Registry, model: &Model) -> Vec<Rc<Entry>> {
    let commands = registry
        .specs()
        .iter()
        .filter(|spec| spec.listed && !UNLISTED.contains(&spec.id.as_str()))
        .map(|spec| Entry {
            label: spec.title.clone(),
            detail: String::new(),
            command: Command::new(&spec.id),
            ordinal: 0,
        });
    let projects = model
        .projects_newest_first()
        .into_iter()
        .map(|project| Entry {
            label: project.name.clone(),
            detail: "Project".into(),
            command: Command::with_arg("project.select", project.id.to_string()),
            ordinal: 0,
        });
    let sessions = model
        .sessions_by_project_newest_first()
        .into_iter()
        .flat_map(|(project, sessions)| sessions.into_iter().map(move |session| (project, session)))
        .map(|(project, session)| Entry {
            label: session.title.clone(),
            detail: format!("Session / {}", project.name),
            command: Command::with_arg("session.select", session.id.to_string()),
            ordinal: 0,
        });
    let settings = Page::ALL
        .into_iter()
        .filter(|page| *page != Page::Accounts)
        .map(|page| Entry {
            label: page.title().into(),
            detail: "Settings".into(),
            command: Command::with_arg("settings.open", page.id()),
            ordinal: 0,
        });
    commands
        .chain(projects)
        .chain(sessions)
        .chain(settings)
        .enumerate()
        .map(|(ordinal, mut entry)| {
            entry.ordinal = ordinal;
            Rc::new(entry)
        })
        .collect()
}

fn filter_entries(query: &str, entries: &[Rc<Entry>]) -> Vec<Rc<Entry>> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut matcher = Matcher::new(nucleo_matcher::Config::DEFAULT);
    let mut chars = Vec::new();
    let mut combined = String::new();
    let mut matches: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let mut score =
                |text: &str| pattern.score(Utf32Str::new(text, &mut chars), &mut matcher);
            let rank = score(&entry.label)
                .or_else(|| score(&entry.command.id))
                .or_else(|| {
                    combined.clear();
                    combined.push_str(&entry.detail);
                    combined.push(' ');
                    combined.push_str(&entry.label);
                    score(&combined)
                })?;
            Some((rank, Rc::clone(entry)))
        })
        .collect();
    matches.sort_by_key(|(rank, entry)| (std::cmp::Reverse(*rank), entry.ordinal));
    matches.into_iter().map(|(_, entry)| entry).collect()
}

fn entries(registry: &Registry, model: &Model, cache: &EntryCache) -> SharedEntries {
    let key = EntryKey {
        commands: registry.revision(),
        sessions: model.session_order_revision(),
        session_count: model.sessions.len(),
        project_count: model.projects.len(),
    };
    if let Some((cached, entries)) = &*cache.borrow()
        && *cached == key
    {
        return Rc::clone(entries);
    }
    let entries = Rc::new(compute_entries(registry, model));
    *cache.borrow_mut() = Some((key, Rc::clone(&entries)));
    entries
}

fn matches(state: &State, registry: &Registry, model: &Model) -> SharedEntries {
    let key = MatchKey {
        query: state.query.clone(),
        commands: registry.revision(),
        sessions: model.session_order_revision(),
        session_count: model.sessions.len(),
        project_count: model.projects.len(),
    };
    if let Some((cached, entries)) = &*state.matches.borrow()
        && *cached == key
    {
        return Rc::clone(entries);
    }
    let base = entries(registry, model, &state.entries);
    let entries = if state.query.trim().is_empty() {
        base
    } else {
        let previous = state
            .matches
            .borrow()
            .as_ref()
            .map(|(key, entries)| (key.query.clone(), Rc::clone(entries)));
        let candidates = previous
            .filter(|(query, _)| {
                !state.query.contains('!')
                    && !query.contains('!')
                    && state.query.len() > query.len()
                    && state.query.starts_with(query.as_str())
            })
            .map(|(_, entries)| entries)
            .unwrap_or(base);
        Rc::new(filter_entries(&state.query, &candidates))
    };
    *state.matches.borrow_mut() = Some((key, Rc::clone(&entries)));
    entries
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

fn choose(state: &mut State, entries: SharedEntries, index: usize) -> Vec<Action> {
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
            entry.detail.clone()
        } else {
            cx.keymap
                .key_for(&entry.command.id)
                .map_or_else(String::new, |key| key.to_string())
        };
        let hint_width = unicode_width::UnicodeWidthStr::width(hint.as_str());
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
    fn extending_an_exclusion_search_reconsiders_previously_excluded_entries() {
        let app = booted(100, 30);
        let registry = Registry::builtin();
        let mut state = State {
            query: "!rename".into(),
            ..Default::default()
        };
        let _ = matches(&state, &registry, &app.model);
        state.query.push('s');
        let results = matches(&state, &registry, &app.model);
        assert!(
            results
                .iter()
                .any(|entry| entry.command.id == "session.rename")
        );
    }

    #[test]
    fn typed_and_pasted_tied_results_have_the_same_order() {
        let mut app = booted(100, 30);
        app.model.sessions[0].title = "tied result".into();
        app.model.sessions[1].title = "tied result".into();
        let registry = Registry::builtin();
        let mut typed = State::default();
        for c in "tied".chars() {
            typed.query.push(c);
            let _ = matches(&typed, &registry, &app.model);
        }
        let pasted = State {
            query: "tied".into(),
            ..Default::default()
        };
        let typed: Vec<_> = matches(&typed, &registry, &app.model)
            .iter()
            .map(|entry| entry.command.clone())
            .collect();
        let pasted: Vec<_> = matches(&pasted, &registry, &app.model)
            .iter()
            .map(|entry| entry.command.clone())
            .collect();
        assert_eq!(typed, pasted);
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
}

mod usage;

use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::i18n::{self, Key, Language};
use crate::keymap::{Binding, KeyCombo, When};
use crate::picker::{Kind, Purpose, Spec};
use crate::prefs::Prefs;
use crate::{model::Model, theme::Role, ui};
use hl_core::{AccountId, EngineCommand, Notice, NoticeLevel, ProviderId, fold_search_text};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Margin, Rect};
use std::collections::{HashMap, HashSet};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Accounts,
    Providers,
    Theme,
    Language,
    Keybindings,
    Defaults,
    Nodes,
}

impl Page {
    pub const ALL: [Self; 7] = [
        Self::Accounts,
        Self::Providers,
        Self::Theme,
        Self::Language,
        Self::Keybindings,
        Self::Defaults,
        Self::Nodes,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Accounts => "accounts",
            Self::Providers => "providers",
            Self::Theme => "theme",
            Self::Language => "language",
            Self::Keybindings => "keybindings",
            Self::Defaults => "defaults",
            Self::Nodes => "nodes",
        }
    }

    pub fn title(self) -> &'static str {
        self.title_for(Language::English)
    }

    pub fn title_for(self, lang: Language) -> &'static str {
        match self {
            Page::Accounts => i18n::t(lang, Key::SettingsAccountsTitle),
            Page::Providers => i18n::t(lang, Key::SettingsProvidersTitle),
            Page::Theme => i18n::t(lang, Key::SettingsThemeTitle),
            Page::Language => i18n::t(lang, Key::SettingsLanguageTitle),
            Page::Keybindings => i18n::t(lang, Key::SettingsKeybindingsTitle),
            Page::Defaults => i18n::t(lang, Key::SettingsDefaultsTitle),
            Page::Nodes => i18n::t(lang, Key::SettingsNodesTitle),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: Option<Page>,
    cursor: usize,
    keybinding_filter: String,
    default_account: Option<AccountId>,
    versions: HashMap<ProviderId, String>,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Command(Command),
    Open(Page),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
    Picked {
        tag: String,
        value: String,
    },
    ProviderVersion {
        provider: ProviderId,
        version: String,
    },
}

pub fn commands() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new("settings.open", "Settings: open"),
        CommandSpec::new("settings.openNodes", "Nodes: open federated node sessions"),
        CommandSpec::new("settings.close", "Settings: close").hidden(),
        CommandSpec::new("settings.apply", "Settings: apply the selected option").hidden(),
    ]
}

pub fn captures_input(state: &State) -> bool {
    state.open.is_some()
}

pub fn apply_prefs(state: &mut State, prefs: &Prefs) {
    state.default_account = prefs.default_account;
}

pub fn write_prefs(state: &State, prefs: &mut Prefs) {
    prefs.default_account = state.default_account;
}

pub(crate) fn default_account(state: &State) -> Option<AccountId> {
    state.default_account
}

fn show(state: &mut State, page: Page, cx: &UpdateCx) -> Vec<Action> {
    state.open = Some(page);
    state.keybinding_filter.clear();
    state.cursor = match page {
        Page::Theme => cx
            .themes
            .iter()
            .position(|name| name.as_str() == cx.theme.name.as_ref())
            .unwrap_or(0),
        Page::Language => Language::ALL
            .iter()
            .position(|lang| *lang == cx.language)
            .unwrap_or(0),
        Page::Defaults => cx
            .model
            .session_accounts()
            .position(|account| Some(account.id) == state.default_account)
            .map_or(0, |i| i + 1),
        _ => 0,
    };
    if page == Page::Providers && state.versions.is_empty() {
        return vec![Action::Effect(Effect::ReadProviderVersions)];
    }
    Vec::new()
}

fn node_connect_command(peer: &str, session: Option<hl_core::SessionId>) -> String {
    let mut command = format!("hyperlattice daemon connect --node {peer}");
    if let Some(session) = session {
        command.push_str(&format!(" --session {session}"));
    }
    command
}

fn select(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    match state.open {
        Some(Page::Accounts) => {
            if state.cursor == 0 {
                state.open = None;
                return vec![Action::Command(Command::new("accounts.add"))];
            }
            if state.cursor == 1 {
                return vec![
                    Action::SetUsageShowRemaining(!cx.usage_show_remaining),
                    Action::Effect(Effect::SavePrefs),
                ];
            }
            let actions: Vec<Action> = usage::accounts(cx.model)
                .get(state.cursor - 2)
                .map(|account| {
                    Action::Command(Command::with_arg("accounts.signIn", account.id.to_string()))
                })
                .into_iter()
                .collect();
            if !actions.is_empty() {
                state.open = None;
            }
            actions
        }
        Some(Page::Theme) => cx
            .themes
            .get(state.cursor)
            .map(|name| Action::Effect(Effect::LoadTheme(name.clone())))
            .into_iter()
            .collect(),
        Some(Page::Language) => Language::ALL
            .get(state.cursor)
            .copied()
            .map(|lang| vec![Action::SetLanguage(lang), Action::Effect(Effect::SavePrefs)])
            .unwrap_or_default(),
        Some(Page::Defaults) => {
            state.default_account = state
                .cursor
                .checked_sub(1)
                .and_then(|index| cx.model.session_accounts().nth(index))
                .map(|account| account.id);
            vec![Action::Effect(Effect::SavePrefs)]
        }
        Some(Page::Keybindings) => {
            let rows = keybinding_rows(
                cx.keymap.bindings(),
                cx.commands.specs(),
                &state.keybinding_filter,
                cx.language,
            );
            state.cursor = state.cursor.min(rows.len().saturating_sub(1));
            if let Some(row) = rows.get(state.cursor) {
                return vec![Action::OpenPicker(Spec {
                    title: format!("Rebind {} (e.g. ctrl+k, alt+p)", row.command.id),
                    kind: Kind::Input {
                        initial: row
                            .key
                            .map(|key| key.to_string().to_lowercase())
                            .unwrap_or_default(),
                    },
                    purpose: Purpose::RebindKey {
                        command: row.command.id.clone(),
                        arg: row.command.arg.clone(),
                        when: row.when.as_ref().map(ToString::to_string),
                    },
                })];
            }
            Vec::new()
        }
        Some(Page::Nodes) => {
            let rows = node_rows(cx.model, cx.language);
            let Some(row) = rows.get(state.cursor) else {
                return Vec::new();
            };
            let Some(peer) = &row.peer else {
                return Vec::new();
            };
            if !row.connected {
                return vec![Action::Notify(Notice {
                    level: NoticeLevel::Warning,
                    text: format!("{peer} is offline"),
                })];
            }
            state.open = None;
            vec![Action::Effect(Effect::RunInTerminal {
                cwd: None,
                command: node_connect_command(peer, row.session),
            })]
        }
        _ => Vec::new(),
    }
}

struct NodeRow {
    line: String,
    peer: Option<String>,
    connected: bool,
    session: Option<hl_core::SessionId>,
}

fn node_rows(model: &Model, lang: Language) -> Vec<NodeRow> {
    if model.remote_peers.is_empty() {
        return vec![NodeRow {
            line: i18n::t(lang, Key::SettingsNoFederatedPeers).into(),
            peer: None,
            connected: false,
            session: None,
        }];
    }
    let mut rows = Vec::new();
    for peer in model.remote_peers.values() {
        let mut parts = vec![
            if peer.connected {
                i18n::t(lang, Key::SettingsOnline).into()
            } else {
                i18n::t(lang, Key::SettingsOffline).into()
            },
            format!("{} chats", peer.sessions.len()),
        ];
        if let Some(load) = &peer.load {
            if load.active_turns > 0 {
                parts.push(format!("{} active", load.active_turns));
            }
            if let Some(cpu) = load.cpu_load {
                parts.push(format!("{:.0}% cpu", cpu * 100.0));
            }
            if let Some(memory) = load.memory_available_bytes {
                parts.push(format!("{:.1} GiB free", memory as f64 / 1024_f64.powi(3)));
            }
        }
        rows.push(NodeRow {
            line: format!("{}  ·  {}", peer.name, parts.join("  ·  ")),
            peer: Some(peer.name.clone()),
            connected: peer.connected,
            session: None,
        });
        for session in &peer.sessions {
            let status = format!("{:?}", session.status).to_lowercase();
            rows.push(NodeRow {
                line: format!("  {status}  {}  —  {}", session.project_name, session.title),
                peer: Some(peer.name.clone()),
                connected: peer.connected,
                session: Some(session.session),
            });
        }
    }
    rows
}

fn node_lines(model: &Model, lang: Language) -> Vec<String> {
    node_rows(model, lang)
        .into_iter()
        .map(|row| row.line)
        .collect()
}

struct KeybindingRow {
    key: Option<KeyCombo>,
    command: Command,
    title: String,
    when: Option<When>,
}

fn keybinding_key_part_count(key: KeyCombo) -> usize {
    [
        KeyModifiers::CONTROL,
        KeyModifiers::ALT,
        KeyModifiers::SHIFT,
        KeyModifiers::SUPER,
    ]
    .into_iter()
    .filter(|modifier| key.modifiers.contains(*modifier))
    .count()
        + 1
}

fn keybinding_char_matches(c: char, token: &str) -> bool {
    let mut buffer = [0; 4];
    let text = c.encode_utf8(&mut buffer);
    if c.is_ascii() {
        text.eq_ignore_ascii_case(token)
    } else {
        c.to_lowercase().eq(token.chars()) || fold_search_text(text) == token
    }
}

fn keybinding_key_name_matches(code: KeyCode, token: &str) -> bool {
    match code {
        KeyCode::Char(' ') => token == "space",
        KeyCode::Char(c) => keybinding_char_matches(c, token),
        KeyCode::F(number) => {
            token
                .strip_prefix('f')
                .and_then(|number| number.parse::<u8>().ok())
                == Some(number)
        }
        KeyCode::Esc => token == "esc",
        KeyCode::Enter => token == "enter",
        KeyCode::Tab => token == "tab",
        KeyCode::Backspace => token == "backspace",
        KeyCode::Delete => token == "delete",
        KeyCode::Insert => token == "insert",
        KeyCode::Up => token == "up",
        KeyCode::Down => token == "down",
        KeyCode::Left => token == "left",
        KeyCode::Right => token == "right",
        KeyCode::Home => token == "home",
        KeyCode::End => token == "end",
        KeyCode::PageUp => token == "pageup",
        KeyCode::PageDown => token == "pagedown",
        other => fold_search_text(&format!("{other:?}")) == token,
    }
}

fn keybinding_modifier_has_token(key: KeyCombo, token: &str) -> bool {
    [
        (KeyModifiers::CONTROL, "ctrl"),
        (KeyModifiers::ALT, "alt"),
        (KeyModifiers::SHIFT, "shift"),
        (KeyModifiers::SUPER, "super"),
    ]
    .into_iter()
    .any(|(modifier, name)| token == name && key.modifiers.contains(modifier))
}

fn keybinding_key_has_token(key: KeyCombo, token: &str) -> bool {
    keybinding_modifier_has_token(key, token) || keybinding_key_name_matches(key.code, token)
}

fn keybinding_key_has_literal_token(key: KeyCombo, token: &str) -> bool {
    keybinding_modifier_has_token(key, token)
        || match key.code {
            KeyCode::Char(' ') => token == "space",
            KeyCode::Char(c) => c.to_lowercase().eq(token.chars()),
            other => keybinding_key_name_matches(other, token),
        }
}

fn push_keybinding_query_token(tokens: &mut Vec<String>, token: &str) {
    let token = match token {
        "control" => "ctrl",
        "option" => "alt",
        "cmd" | "command" | "meta" | "win" => "super",
        "escape" => "esc",
        "return" => "enter",
        "del" => "delete",
        other => other,
    };
    if !tokens.iter().any(|existing| existing == token) {
        tokens.push(token.into());
    }
}

fn keybinding_query_tokens(query: &str) -> Vec<String> {
    let words: Vec<_> = query.split_whitespace().collect();
    let mut tokens = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if *word == "+" {
            if index == 0 || index + 1 == words.len() {
                push_keybinding_query_token(&mut tokens, "+");
            }
            continue;
        }
        let mut rest = *word;
        let leading_plus_key = rest.starts_with("++");
        if leading_plus_key {
            push_keybinding_query_token(&mut tokens, "+");
            rest = &rest[1..];
        }
        let trailing_plus_key = rest.ends_with("++");
        if trailing_plus_key {
            rest = &rest[..rest.len() - 1];
        }
        for token in rest.split('+').filter(|token| !token.is_empty()) {
            push_keybinding_query_token(&mut tokens, token);
        }
        if trailing_plus_key {
            push_keybinding_query_token(&mut tokens, "+");
        }
    }
    tokens
}

fn keybinding_shortcut_matches(key: KeyCombo, tokens: &[String]) -> bool {
    !tokens.is_empty()
        && tokens
            .iter()
            .all(|token| keybinding_key_has_token(key, token))
}

fn keybinding_shortcut_exactly_matches(key: KeyCombo, tokens: &[String]) -> bool {
    keybinding_key_part_count(key) == tokens.len()
        && tokens
            .iter()
            .all(|token| keybinding_key_has_literal_token(key, token))
}

fn keybinding_rows(
    bindings: &[Binding],
    specs: &[CommandSpec],
    filter: &str,
    language: Language,
) -> Vec<KeybindingRow> {
    let mut unconditional_keys = HashSet::new();
    let mut shadowed = HashSet::new();
    for (index, binding) in bindings.iter().enumerate().rev() {
        if unconditional_keys.contains(&binding.key) {
            shadowed.insert(index);
        }
        if binding.when.is_none() {
            unconditional_keys.insert(binding.key);
        }
    }

    let titles: HashMap<&str, &str> = specs
        .iter()
        .map(|spec| (spec.id.as_str(), spec.title.as_str()))
        .collect();
    let mut bound = HashSet::new();
    let mut rows = Vec::new();
    for (index, binding) in bindings.iter().enumerate() {
        if shadowed.contains(&index) {
            continue;
        }
        bound.insert(binding.command.id.as_str());
        let title = titles
            .get(binding.command.id.as_str())
            .map_or_else(|| binding.command.id.clone(), |title| (*title).to_owned());
        rows.push(KeybindingRow {
            key: Some(binding.key),
            command: binding.command.clone(),
            title,
            when: binding.when.clone(),
        });
    }
    rows.extend(
        specs
            .iter()
            .filter(|spec| {
                spec.listed && !spec.argument_required && !bound.contains(spec.id.as_str())
            })
            .map(|spec| KeybindingRow {
                key: None,
                command: Command::new(spec.id.clone()),
                title: spec.title.clone(),
                when: None,
            }),
    );
    let query = fold_search_text(filter.trim());
    if !query.is_empty() {
        let shortcut_query = filter.trim().to_lowercase();
        let shortcut_tokens = keybinding_query_tokens(&shortcut_query);
        rows.retain(|row| {
            let key = row.key.map_or_else(
                || i18n::t(language, Key::SettingsUnassigned).to_owned(),
                |key| key.to_string(),
            );
            let arg = row.command.arg.as_deref().unwrap_or_default();
            let when = row
                .when
                .as_ref()
                .map_or_else(String::new, ToString::to_string);
            [
                key.as_str(),
                row.command.id.as_str(),
                row.title.as_str(),
                arg,
                when.as_str(),
            ]
            .into_iter()
            .any(|text| fold_search_text(text).contains(&query))
                || row
                    .key
                    .is_some_and(|key| keybinding_shortcut_matches(key, &shortcut_tokens))
        });
        rows.sort_by_key(|row| {
            !row.key
                .is_some_and(|key| keybinding_shortcut_exactly_matches(key, &shortcut_tokens))
        });
    }
    rows
}

fn count(state: &State, page: Page, cx: &UpdateCx) -> usize {
    match page {
        Page::Accounts => usage::accounts(cx.model).len() + 2,
        Page::Providers => ProviderId::ALL.len(),
        Page::Theme => cx.themes.len(),
        Page::Language => Language::ALL.len(),
        Page::Keybindings => keybinding_rows(
            cx.keymap.bindings(),
            cx.commands.specs(),
            &state.keybinding_filter,
            cx.language,
        )
        .len(),
        Page::Defaults => cx.model.session_accounts().count() + 1,
        Page::Nodes => node_lines(cx.model, cx.language).len(),
    }
}

fn body(inner: Rect) -> Rect {
    let header = inner.height.min(1);
    Rect::new(
        inner.x,
        inner.y + header,
        inner.width,
        inner.height - header,
    )
}

fn first_visible(cursor: usize, area: Rect) -> usize {
    (cursor + 1).saturating_sub(usize::from(area.height))
}

pub fn update(state: &mut State, msg: Msg, cx: &UpdateCx) -> Vec<Action> {
    match msg {
        Msg::Command(command) => match command.id.as_str() {
            "settings.openNodes" => return show(state, Page::Nodes, cx),
            "settings.open" => {
                let page = Page::ALL
                    .into_iter()
                    .find(|page| Some(page.id()) == command.arg.as_deref())
                    .unwrap_or(Page::Accounts);
                return show(state, page, cx);
            }
            "settings.close" => state.open = None,
            "settings.apply" => return select(state, cx),
            _ => {}
        },
        Msg::Open(page) => return show(state, page, cx),
        Msg::ProviderVersion { provider, version } => {
            state.versions.insert(provider, version);
        }
        Msg::Key(key) => {
            let Some(page) = state.open else {
                return Vec::new();
            };
            let limit = count(state, page, cx).saturating_sub(1);
            match key.code {
                KeyCode::Esc
                    if page == Page::Keybindings && !state.keybinding_filter.is_empty() =>
                {
                    state.keybinding_filter.clear();
                    state.cursor = 0;
                }
                KeyCode::Esc => state.open = None,
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                    let index = Page::ALL.iter().position(|&p| p == page).unwrap_or(0);
                    let len = Page::ALL.len();
                    let offset = if matches!(key.code, KeyCode::BackTab | KeyCode::Left) {
                        len - 1
                    } else {
                        1
                    };
                    return show(state, Page::ALL[(index + offset) % len], cx);
                }
                KeyCode::Up => state.cursor = state.cursor.min(limit).saturating_sub(1),
                KeyCode::Down => state.cursor = (state.cursor + 1).min(limit),
                KeyCode::Home => state.cursor = 0,
                KeyCode::End => state.cursor = limit,
                KeyCode::Enter => return vec![Action::Command(Command::new("settings.apply"))],
                KeyCode::Backspace
                    if page == Page::Keybindings && !state.keybinding_filter.is_empty() =>
                {
                    state.keybinding_filter.pop();
                    state.cursor = 0;
                }
                KeyCode::Char('u')
                    if page == Page::Keybindings
                        && key
                            .modifiers
                            .contains(ratatui::crossterm::event::KeyModifiers::CONTROL)
                        && !state.keybinding_filter.is_empty() =>
                {
                    state.keybinding_filter.clear();
                    state.cursor = 0;
                }
                KeyCode::Char(c)
                    if page == Page::Keybindings
                        && !key.modifiers.intersects(
                            ratatui::crossterm::event::KeyModifiers::CONTROL
                                | ratatui::crossterm::event::KeyModifiers::ALT
                                | ratatui::crossterm::event::KeyModifiers::SUPER,
                        ) =>
                {
                    state.keybinding_filter.push(c);
                    state.cursor = 0;
                }
                KeyCode::Char('d') if page == Page::Nodes => {
                    state.open = None;
                    return vec![Action::Effect(Effect::RunInTerminal {
                        cwd: None,
                        command: "hyperlattice daemon discover --add".into(),
                    })];
                }
                KeyCode::Char('r') if page == Page::Accounts => {
                    return vec![Action::Command(Command::new("usage.refresh"))];
                }
                KeyCode::Char('a' | '+') if page == Page::Accounts => {
                    state.open = None;
                    return vec![Action::Command(Command::new("accounts.add"))];
                }
                KeyCode::Char('d') | KeyCode::Delete if page == Page::Accounts => {
                    if let Some(account) = state
                        .cursor
                        .checked_sub(2)
                        .and_then(|index| usage::accounts(cx.model).get(index).copied())
                    {
                        state.open = None;
                        return vec![Action::Command(Command::with_arg(
                            "accounts.remove",
                            account.id.to_string(),
                        ))];
                    }
                }
                KeyCode::Char('x') if page == Page::Accounts => {
                    if let Some(account) = state
                        .cursor
                        .checked_sub(2)
                        .and_then(|index| usage::accounts(cx.model).get(index).copied())
                    {
                        return vec![Action::Effect(Effect::Engine(EngineCommand::SignOut {
                            account: account.id,
                        }))];
                    }
                }
                _ => {}
            }
        }
        Msg::Mouse(mouse) => {
            let Some(page) = state.open else {
                return Vec::new();
            };
            let limit = count(state, page, cx).saturating_sub(1);
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    state.cursor = state.cursor.min(limit).saturating_sub(3)
                }
                MouseEventKind::ScrollDown => state.cursor = (state.cursor + 3).min(limit),
                MouseEventKind::Down(MouseButton::Left) if page == Page::Accounts => {
                    match usage::hit(
                        state.cursor.min(limit),
                        cx.model,
                        cx.theme,
                        cx.usage_show_remaining,
                        cx.layout.area,
                        mouse.column,
                        mouse.row,
                    ) {
                        None => state.open = None,
                        Some(Some(item @ (0 | 1))) => {
                            state.cursor = item;
                            return vec![Action::Command(Command::new("settings.apply"))];
                        }
                        Some(Some(item)) => state.cursor = item,
                        Some(None) => {}
                    }
                }
                MouseEventKind::Down(MouseButton::Left) => {
                    let inner = cx.layout.area.inner(Margin::new(1, 1));
                    let area = body(inner);
                    if count(state, page, cx) > 0 && ui::contains(area, mouse.column, mouse.row) {
                        let index = first_visible(state.cursor.min(limit), area)
                            + usize::from(mouse.row - area.y);
                        if index <= limit {
                            state.cursor = index;
                            return vec![Action::Command(Command::new("settings.apply"))];
                        }
                    }
                }
                _ => {}
            }
        }
        Msg::Paste(text) if state.open == Some(Page::Keybindings) => {
            let before = state.keybinding_filter.len();
            state
                .keybinding_filter
                .extend(text.chars().filter(|c| !c.is_control()));
            if state.keybinding_filter.len() != before {
                state.cursor = 0;
            }
        }
        Msg::Paste(_) | Msg::Picked { .. } => {}
    }
    Vec::new()
}

fn lines(state: &State, page: Page, cx: &ViewCx) -> Vec<String> {
    let lang = cx.language;
    match page {
        Page::Accounts => Vec::new(),
        Page::Providers => ProviderId::ALL
            .into_iter()
            .map(|provider| {
                let version = state
                    .versions
                    .get(&provider)
                    .map_or(i18n::t(lang, Key::SettingsChecking), String::as_str);
                format!("{}  ·  {version}", provider.name())
            })
            .collect(),
        Page::Theme => cx
            .themes
            .iter()
            .map(|name| {
                if name.as_str() == cx.theme.name.as_ref() {
                    format!("{name}  ·  {}", i18n::t(lang, Key::SettingsActive))
                } else {
                    name.clone()
                }
            })
            .collect(),
        Page::Language => Language::ALL
            .iter()
            .map(|item| {
                let label = item.display_name();
                if *item == lang {
                    format!("{label}  ·  {}", i18n::t(lang, Key::SettingsActive))
                } else {
                    label
                }
            })
            .collect(),
        Page::Keybindings => keybinding_rows(
            cx.keymap.bindings(),
            cx.commands.specs(),
            &state.keybinding_filter,
            lang,
        )
        .into_iter()
        .map(|row| {
            let key = row.key.map_or_else(
                || i18n::t(lang, Key::SettingsUnassigned).to_owned(),
                |key| key.to_string(),
            );
            let arg = row.command.arg.as_deref().unwrap_or("");
            let when = row
                .when
                .as_ref()
                .map_or_else(String::new, |when| format!("when {when}"));
            let padding = 18usize.saturating_sub(key.width());
            let key = format!("{key}{}", " ".repeat(padding));
            format!("{key} {:<24} {:<4} {when}", row.command.id, arg)
        })
        .collect(),
        Page::Nodes => node_lines(cx.model, lang),
        Page::Defaults => std::iter::once((
            None,
            i18n::t(lang, Key::SettingsNoPreferredAccount).to_owned(),
        ))
        .chain(
            cx.model
                .session_accounts()
                .map(|account| (Some(account.id), account.display_name())),
        )
        .map(|(id, label)| {
            if id == state.default_account {
                format!("{label}  ·  {}", i18n::t(lang, Key::SettingsDefault))
            } else {
                label
            }
        })
        .collect(),
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(page) = state.open else {
        return;
    };
    if page == Page::Accounts {
        return usage::view(state.cursor, cx.usage_show_remaining, cx, area, buf);
    }
    let Some(inner) = ui::panel(area, buf, page.title_for(cx.language), cx.theme) else {
        return;
    };
    let area = body(inner);
    let hint = match page {
        Page::Theme | Page::Language | Page::Defaults => {
            i18n::t(cx.language, Key::SettingsHintApply).to_owned()
        }
        Page::Keybindings => {
            let hint = i18n::t(cx.language, Key::SettingsHintRebind);
            if state.keybinding_filter.is_empty() {
                hint.to_owned()
            } else {
                format!(
                    "{}: {}   ·   {}",
                    i18n::t(cx.language, Key::SettingsFilter),
                    state.keybinding_filter,
                    hint
                )
            }
        }
        Page::Nodes => i18n::t(cx.language, Key::SettingsHintNodes).to_owned(),
        _ => i18n::t(cx.language, Key::SettingsHintDefault).to_owned(),
    };
    buf.set_stringn(
        inner.x,
        inner.y,
        hint,
        usize::from(inner.width),
        cx.theme.fg(Role::TextMuted),
    );
    let rows = lines(state, page, cx);
    let cursor = state.cursor.min(rows.len().saturating_sub(1));
    let first = first_visible(cursor, area);
    for (y, (index, line)) in (area.y..area.bottom()).zip(rows.into_iter().enumerate().skip(first))
    {
        let style = if index == cursor {
            cx.theme.pair(Role::SelectionFg, Role::SelectionBg)
        } else {
            cx.theme.fg(Role::Text)
        };
        buf.set_style(Rect::new(area.x, y, area.width, 1), style);
        buf.set_stringn(area.x, y, line, usize::from(area.width), style);
    }
}

#[cfg(test)]
mod tests {
    use super::{keybinding_rows, node_connect_command};
    use crate::app::{Action, Effect, update};
    use crate::commands::Command;
    use crate::i18n::Language;
    use crate::keymap::{Binding, KeyCombo};
    use crate::prefs::Prefs;
    use crate::terminal::Operation;
    use crate::testing::{booted, booted_with_prefs, press, render, type_text};
    use hl_core::{AccountSlot, EngineCommand, LoginMethod, Profile, UsageState};

    #[test]
    fn keybinding_search_matches_modifier_and_key_in_any_order() {
        let bindings = vec![Binding {
            key: KeyCombo::parse("ctrl+k").unwrap(),
            command: Command::new("palette.open"),
            when: None,
        }];
        let specs = vec![crate::commands::CommandSpec::new(
            "palette.open",
            "Open command palette",
        )];
        for query in ["ctrl k", "k ctrl", "control+k", "K CONTROL"] {
            let rows = keybinding_rows(&bindings, &specs, query, crate::i18n::Language::English);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].command.id, "palette.open");
        }
        assert!(
            keybinding_rows(&bindings, &specs, "shift k", crate::i18n::Language::English)
                .is_empty()
        );

        let shifted = vec![
            Binding {
                key: KeyCombo::parse("ctrl+shift+g").unwrap(),
                command: Command::new("terminal.grid"),
                when: None,
            },
            Binding {
                key: KeyCombo::parse("ctrl+g").unwrap(),
                command: Command::new("editor.external"),
                when: None,
            },
        ];
        let rows = keybinding_rows(&shifted, &[], "ctrl g", crate::i18n::Language::English);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].command.id, "editor.external");
        assert_eq!(rows[1].command.id, "terminal.grid");
        for query in ["shift g", "g shift", "shift+g", "g+shift"] {
            let rows = keybinding_rows(&shifted, &[], query, crate::i18n::Language::English);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].command.id, "terminal.grid");
        }
        assert_eq!(
            keybinding_rows(&shifted, &[], "ctrl", crate::i18n::Language::English).len(),
            2
        );

        let plus = vec![Binding {
            key: KeyCombo::parse("ctrl++").unwrap(),
            command: Command::new("test.plus"),
            when: None,
        }];
        for query in ["ctrl++", "ctrl +", "+ ctrl", "++ctrl"] {
            let rows = keybinding_rows(&plus, &[], query, crate::i18n::Language::English);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].command.id, "test.plus");
        }

        let rows = keybinding_rows(
            &bindings,
            &specs,
            "control+",
            crate::i18n::Language::English,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command.id, "palette.open");
        let rows = keybinding_rows(
            &bindings,
            &specs,
            "ctrl + k",
            crate::i18n::Language::English,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].command.id, "palette.open");

        let accented = vec![
            Binding {
                key: KeyCombo::parse("ctrl+é").unwrap(),
                command: Command::new("test.accented"),
                when: None,
            },
            Binding {
                key: KeyCombo::parse("ctrl+e").unwrap(),
                command: Command::new("test.literal"),
                when: None,
            },
        ];
        for query in ["é ctrl", "É CTRL"] {
            let rows = keybinding_rows(&accented, &[], query, crate::i18n::Language::English);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].command.id, "test.accented");
        }
        let rows = keybinding_rows(&accented, &[], "e ctrl", crate::i18n::Language::English);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].command.id, "test.literal");
        assert_eq!(rows[1].command.id, "test.accented");

        for (key, query) in [("ctrl+enter", "ctrl return"), ("ctrl+delete", "ctrl del")] {
            let aliases = vec![Binding {
                key: KeyCombo::parse(key).unwrap(),
                command: Command::new("test.alias"),
                when: None,
            }];
            let rows = keybinding_rows(&aliases, &[], query, crate::i18n::Language::English);
            assert_eq!(rows.len(), 1, "{query}");
            assert_eq!(rows[0].command.id, "test.alias");
        }
    }

    #[test]
    fn keybindings_filter_finds_unassigned_commands_and_rebinds() {
        let mut state = booted(120, 35);
        update(
            &mut state,
            Action::Command(Command::with_arg("settings.open", "keybindings")),
        );
        assert!(render(&state).contains("Keybindings"));

        press(&mut state, "down");
        assert_eq!(state.settings.cursor, 1);
        press(&mut state, "ctrl+u");
        assert_eq!(state.settings.cursor, 1);

        type_text(&mut state, "/");
        assert!(render(&state).contains("Filter: /"));
        press(&mut state, "esc");

        type_text(&mut state, "k ctrl");
        let screen = render(&state);
        assert!(screen.contains("Filter: k ctrl"), "{screen}");
        assert!(screen.contains("palette.open"), "{screen}");

        press(&mut state, "esc");
        type_text(&mut state, "display");
        let screen = render(&state);
        assert!(screen.contains("Filter: display"), "{screen}");
        assert!(screen.contains("session.name"), "{screen}");
        assert!(!screen.contains("session.archive"), "{screen}");

        press(&mut state, "esc");
        type_text(&mut state, "archive");
        let screen = render(&state);
        let archive_row = screen
            .lines()
            .find(|line| line.contains("session.archive"))
            .unwrap_or_else(|| panic!("no archive row in {screen}"));
        assert!(archive_row.contains("Unassigned"), "{archive_row}");
        assert!(!screen.contains("app.quit"), "{screen}");

        press(&mut state, "esc");
        type_text(&mut state, "attach");
        let screen = render(&state);
        assert!(!screen.contains("composer.attach"), "{screen}");

        press(&mut state, "esc");
        type_text(&mut state, "queue");
        let screen = render(&state);
        assert!(!screen.contains("composer.queueMove"), "{screen}");
        assert!(!screen.contains("composer.queueRemove"), "{screen}");

        press(&mut state, "esc");
        type_text(&mut state, "unassigned");
        let screen = render(&state);
        assert!(screen.contains("app.reload"), "{screen}");

        press(&mut state, "esc");
        type_text(&mut state, "session.archive");
        press(&mut state, "enter");
        assert!(render(&state).contains("Rebind session.archive"));
        press(&mut state, "ctrl+u");
        type_text(&mut state, "f9");
        let effects = press(&mut state, "enter");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::SaveKeybinding { key, command, .. }
                if key == "f9" && command == "session.archive"
        )));
    }

    #[test]
    fn keybindings_treat_fully_shadowed_commands_as_unassigned() {
        let mut state = booted(120, 35);
        state.keymap.push(Binding {
            key: KeyCombo::parse("alt+p").unwrap(),
            command: Command::new("session.archive"),
            when: None,
        });
        update(
            &mut state,
            Action::Command(Command::with_arg("settings.open", "keybindings")),
        );

        type_text(&mut state, "composer.model");
        let screen = render(&state);
        let row = screen
            .lines()
            .find(|line| line.contains("composer.model") && !line.contains("Filter:"))
            .unwrap_or_else(|| panic!("no composer.model row in {screen}"));
        assert!(row.contains("Unassigned"), "{row}");
    }

    #[test]
    fn keybinding_selection_stays_usable_after_a_row_becomes_bound() {
        let mut state = booted(120, 35);
        update(
            &mut state,
            Action::Command(Command::with_arg("settings.open", "keybindings")),
        );
        type_text(&mut state, "unassigned");
        press(&mut state, "end");
        press(&mut state, "enter");
        type_text(&mut state, "f9");
        press(&mut state, "enter");

        let stale_cursor = state.settings.cursor;
        press(&mut state, "up");
        assert_eq!(state.settings.cursor, stale_cursor - 2);

        press(&mut state, "enter");
        assert!(render(&state).contains("Rebind"));
    }

    #[test]
    fn keybinding_columns_align_wide_unassigned_labels() {
        fn archive_column(language: Language) -> usize {
            let prefs = Prefs {
                language,
                ..Prefs::default()
            };
            let mut state = booted_with_prefs(120, 35, prefs);
            update(
                &mut state,
                Action::Command(Command::with_arg("settings.open", "keybindings")),
            );
            type_text(&mut state, "archive");
            let screen = render(&state);
            let row = screen
                .lines()
                .find(|line| line.contains("session.archive") && !line.contains("Filter:"))
                .unwrap_or_else(|| panic!("no archive row in {screen}"));
            let at = row.find("session.archive").unwrap();
            row[..at].chars().count()
        }

        assert_eq!(
            archive_column(Language::English),
            archive_column(Language::Japanese)
        );
    }

    #[test]
    fn theme_and_account_defaults_use_the_settings_commands() {
        let mut state = booted(100, 30);
        update(
            &mut state,
            Action::Command(Command::with_arg("settings.open", "theme")),
        );
        assert!(render(&state).contains("dark  ·  Active"));
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::LoadTheme("light".into())]
        );

        update(
            &mut state,
            Action::Command(Command::with_arg("settings.open", "defaults")),
        );
        press(&mut state, "down");
        press(&mut state, "down");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(render(&state).contains("Codex work  ·  Default"));
        press(&mut state, "esc");
        press(&mut state, "ctrl+n");
        let [Effect::Engine(EngineCommand::CreateSession { account, .. })] =
            press(&mut state, "enter")[..]
        else {
            panic!("the account picker did not create a session");
        };
        assert_eq!(state.model.account(account).unwrap().label, "work");
    }

    #[test]
    fn the_usage_screen_shows_windows_and_refreshes() {
        let mut state = booted(100, 40);
        let target = state
            .model
            .sessions()
            .find(|s| s.title == "fix-auth-bug")
            .unwrap()
            .id;
        update(&mut state, Action::SelectSession(target));
        press(&mut state, "ctrl+u");
        let screen = render(&state);
        assert!(screen.contains("All       2.5M last 5h  ·  63M last 7 days"));
        assert!(screen.contains("Reasoning 398K last 5h  ·  9.5M last 7 days"));
        assert!(screen.contains("Claude main  Max") && screen.contains("updated just now"));
        let row = |label: &str| {
            screen
                .lines()
                .find(|line| line.contains(label))
                .unwrap_or_else(|| panic!("no row for {label}"))
        };
        assert!(row("resets in 2h 10m").contains("5h") && row("resets in 2h 10m").contains("62%"));
        assert!(row("resets in 4d 1h").contains("Week") && row("resets in 4d 1h").contains("21%"));
        assert!(screen.contains("Tokens    1.8M last 5h  ·  21M last 7 days"));
        assert!(screen.contains("Reasoning 310K last 5h  ·  3.9M last 7 days"));
        assert!(screen.contains("stale · read 25m ago"));
        assert!(screen.contains("Tokens    not reported"));
        assert_eq!(
            press(&mut state, "r"),
            vec![Effect::Engine(EngineCommand::RefreshUsage {
                account: None
            })]
        );
    }

    #[test]
    fn usage_display_can_switch_between_consumed_and_remaining() {
        let mut state = booted(100, 40);
        let target = state
            .model
            .sessions()
            .find(|s| s.title == "fix-auth-bug")
            .unwrap()
            .id;
        update(&mut state, Action::SelectSession(target));
        press(&mut state, "ctrl+u");
        let row = |screen: &str, label: &str| {
            screen
                .lines()
                .find(|line| line.contains(label))
                .unwrap_or_else(|| panic!("no row for {label}"))
                .to_owned()
        };
        let screen = render(&state);
        assert!(screen.contains("Usage bars") && screen.contains("showing consumed quota"));
        assert!(row(&screen, "resets in 2h 10m").contains("62% used"));
        press(&mut state, "down");
        assert_eq!(press(&mut state, "enter"), vec![Effect::SavePrefs]);
        assert!(state.prefs().usage_show_remaining);
        let screen = render(&state);
        assert!(screen.contains("showing remaining allowance"));
        assert!(row(&screen, "resets in 2h 10m").contains("38% left"));
        assert!(row(&screen, "resets in 4d 1h").contains("79% left"));
    }

    #[test]
    fn connects_only_the_selected_account_slot() {
        let mut state = crate::testing::empty(100, 30);
        let accounts = AccountSlot::USAGE
            .into_iter()
            .map(|slot| hl_core::Account {
                id: slot.id(),
                provider: slot.provider(),
                label: slot.label().into(),
                identity: None,
                profile: Profile::Isolated(slot.slug().into()),
                login: vec![LoginMethod::Token, LoginMethod::Terminal],
                removable: false,
            })
            .collect();
        let usage = AccountSlot::USAGE
            .into_iter()
            .map(|slot| {
                let state = if slot == AccountSlot::CodexMain {
                    UsageState::Fresh(vec![hl_core::UsageWindow {
                        label: "7d".into(),
                        used_pct: 33.0,
                        resets_at: Some(state.model.now + chrono::Duration::minutes(816)),
                    }])
                } else {
                    UsageState::SignedOut
                };
                (slot.id(), state)
            })
            .collect();
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::Snapshot(hl_core::Snapshot {
                accounts,
                usage,
                ..hl_core::Snapshot::default()
            })),
        );
        press(&mut state, "ctrl+b");
        let screen = render(&state);
        let row: String = screen
            .lines()
            .find(|line| line.contains("Codex Main"))
            .expect("the signed-in account is listed")
            .chars()
            .take(31)
            .collect();
        assert!(
            row.contains("33%") && row.trim_end().ends_with("14h"),
            "{row}"
        );
        for name in ["Codex Alt", "Devin Main", "Devin Alt"] {
            assert!(!screen.contains(name), "{name} is signed out but shown");
        }
        update(&mut state, Action::Command(Command::new("accounts.open")));
        let screen = render(&state);
        assert!(
            screen.contains("Codex Main") && screen.contains("resets in 13h 36m"),
            "{screen}"
        );
        assert!(!screen.contains("Devin Alt"));
        press(&mut state, "home");
        press(&mut state, "enter");
        let screen = render(&state);
        assert!(screen.contains("Sign in to Devin Alt") && screen.contains("signed out"));
        assert!(!screen.contains("Sign in to Codex Main"));
        press(&mut state, "down");
        press(&mut state, "down");
        press(&mut state, "enter");
        assert!(render(&state).contains("Connect Devin Alt"));
        assert!(render(&state).contains("Sign in with the official CLI"));
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::SignIn {
                account: AccountSlot::DevinAlt.id(),
                method: LoginMethod::Terminal,
                value: None,
            })]
        );

        update(&mut state, Action::Command(Command::new("accounts.add")));
        press(&mut state, "down");
        press(&mut state, "down");
        press(&mut state, "enter");
        press(&mut state, "enter");
        crate::testing::type_text(&mut state, "secret-key");
        let screen = render(&state);
        assert!(!screen.contains("secret-key") && screen.contains("••••"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::SignIn {
                account: AccountSlot::DevinAlt.id(),
                method: LoginMethod::Token,
                value: Some("secret-key".into()),
            })]
        );
    }

    #[test]
    fn accounts_are_added_signed_out_and_removed_from_settings_and_the_switcher() {
        let mut state = booted(110, 30);
        update(&mut state, Action::Command(Command::new("accounts.open")));
        let screen = render(&state);
        assert!(screen.contains("+ Add account"));
        assert!(screen.contains("Claude main"));

        press(&mut state, "enter");
        assert!(render(&state).contains("Add account: choose a provider"));
        press(&mut state, "down");
        press(&mut state, "enter");
        assert!(render(&state).contains("Account name for Claude"));
        press(&mut state, "ctrl+u");
        crate::testing::type_text(&mut state, "Work");
        press(&mut state, "enter");
        let methods = render(&state);
        assert!(methods.contains("Sign in to Claude Work"));
        assert!(methods.contains("Sign in with browser"));
        assert!(methods.contains("Enter API key or token"));

        press(&mut state, "down");
        press(&mut state, "enter");
        crate::testing::type_text(&mut state, "sk-ant-secret");
        let masked = render(&state);
        assert!(!masked.contains("sk-ant-secret") && masked.contains("••••"));
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddAccount {
                provider: hl_core::ProviderId::Claude,
                label: "Work".into(),
                method: LoginMethod::Token,
                value: Some("sk-ant-secret".into()),
            })]
        );

        crate::testing::type_text(&mut state, "/add-account devin");
        press(&mut state, "enter");
        assert!(render(&state).contains("Account name for Devin"));
        press(&mut state, "enter");
        assert!(render(&state).contains("Sign in with ACP"));
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::AddAccount {
                provider: hl_core::ProviderId::Devin,
                label: "Alt".into(),
                method: LoginMethod::Acp,
                value: None,
            })]
        );

        let custom_id = hl_core::AccountId::from_u128(0x9999);
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::AccountUpserted(hl_core::Account {
                id: custom_id,
                provider: hl_core::ProviderId::Claude,
                label: "Work".into(),
                identity: Some(hl_core::Identity {
                    email: "API key".into(),
                    plan: Some("API".into()),
                }),
                profile: Profile::ApiKey {
                    secret_ref: "claude-work".into(),
                },
                login: hl_core::ProviderId::Claude.login_methods().to_vec(),
                removable: true,
            })),
        );
        update(&mut state, Action::Command(Command::new("accounts.open")));
        press(&mut state, "end");
        assert_eq!(
            press(&mut state, "x"),
            vec![Effect::Engine(EngineCommand::SignOut {
                account: custom_id
            })]
        );
        press(&mut state, "d");
        assert!(render(&state).contains("Remove Claude Work"));
        press(&mut state, "down");
        assert_eq!(
            press(&mut state, "enter"),
            vec![Effect::Engine(EngineCommand::RemoveAccount {
                account: custom_id,
            })]
        );

        press(&mut state, "alt+s");
        assert!(render(&state).contains("+ Add account"));
        crate::testing::type_text(&mut state, "add");
        press(&mut state, "enter");
        assert!(render(&state).contains("Add account: choose a provider"));
    }
    #[test]
    fn the_nodes_screen_lists_federated_peer_sessions() {
        let mut state = booted(110, 30);
        update(
            &mut state,
            Action::Engine(hl_core::EngineEvent::PeerNode {
                node: hl_core::NodeId::from_u128(1),
                name: "earth".into(),
                connected: true,
                sessions: vec![hl_core::NodeSessionSummary {
                    session: hl_core::SessionId::from_u128(2),
                    project: hl_core::ProjectId::from_u128(3),
                    project_name: "hyperlattice".into(),
                    title: "distributed shell".into(),
                    status: hl_core::SessionStatus::Running,
                    updated_at: chrono::Utc::now(),
                }],
                capabilities: None,
                load: Some(hl_core::NodeLoad {
                    active_turns: 2,
                    sessions: 1,
                    cpu_load: Some(0.5),
                    memory_available_bytes: Some(8 * 1024 * 1024 * 1024),
                    memory_load: Some(0.5),
                    provider_headroom: Default::default(),
                    accounts: Vec::new(),
                }),
            }),
        );
        update(
            &mut state,
            Action::Command(Command::new("settings.openNodes")),
        );
        let screen = render(&state);
        assert!(
            screen
                .contains("earth  ·  online  ·  1 chats  ·  2 active  ·  50% cpu  ·  8.0 GiB free"),
            "{screen}"
        );
        assert!(
            screen.contains("running  hyperlattice  —  distributed shell"),
            "{screen}"
        );
        assert!(screen.contains("d discover"), "{screen}");
        let effects = press(&mut state, "d");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Terminal(Operation::Write { bytes, .. })
                if String::from_utf8_lossy(bytes).contains("hyperlattice daemon discover --add")
        )));
        update(
            &mut state,
            Action::Command(Command::new("settings.openNodes")),
        );
        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Terminal(Operation::Write { bytes, .. })
                if String::from_utf8_lossy(bytes).contains("hyperlattice daemon connect --node earth --session 00000000-0000-0000-0000-000000000002")
        )));
        assert_eq!(
            node_connect_command("earth", Some(hl_core::SessionId::from_u128(2))),
            "hyperlattice daemon connect --node earth --session 00000000-0000-0000-0000-000000000002"
        );
    }

    #[test]
    fn language_page_switches_tui_language_and_persists_pref() {
        let mut state = booted(110, 30);
        update(
            &mut state,
            Action::Command(Command::with_arg("settings.open", "language")),
        );
        let screen = render(&state);
        assert!(screen.contains("Language"), "{screen}");
        assert!(screen.contains("Español (Spanish)"), "{screen}");

        press(&mut state, "down");
        let effects = press(&mut state, "enter");
        assert!(effects.contains(&Effect::SavePrefs), "{effects:?}");
        assert_eq!(state.prefs().language, crate::i18n::Language::Spanish);

        let screen = render(&state);
        assert!(screen.contains("Idioma"), "{screen}");
        assert!(screen.contains("Español (Spanish)  ·  Activo"), "{screen}");

        press(&mut state, "esc");
        update(&mut state, Action::Command(Command::new("help.open")));
        let help_screen = render(&state);
        assert!(help_screen.contains("Atajos de teclado"), "{help_screen}");
    }
}

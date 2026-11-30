use crate::app::{Action, Effect, UpdateCx, ViewCx};
use crate::commands::{Command, CommandSpec};
use crate::model::Model;
use crate::prefs::Prefs;
use crate::{theme::Role, ui};
use hl_core::{AccountId, AccountSlot, Profile, ProviderId, UsageState};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Margin, Rect};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Accounts,
    Providers,
    Theme,
    Keybindings,
    Defaults,
    Usage,
}

impl Page {
    pub const ALL: [Self; 6] = [
        Self::Accounts,
        Self::Providers,
        Self::Theme,
        Self::Keybindings,
        Self::Defaults,
        Self::Usage,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Accounts => "accounts",
            Self::Providers => "providers",
            Self::Theme => "theme",
            Self::Keybindings => "keybindings",
            Self::Defaults => "defaults",
            Self::Usage => "usage",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Page::Accounts => "Accounts",
            Page::Providers => "Providers",
            Page::Theme => "Theme",
            Page::Keybindings => "Keybindings",
            Page::Defaults => "Defaults",
            Page::Usage => "Usage",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct State {
    open: Option<Page>,
    cursor: usize,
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
        CommandSpec::new("settings.close", "Settings: close"),
        CommandSpec::new("settings.apply", "Settings: apply the selected option"),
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
    state.cursor = match page {
        Page::Theme => cx
            .themes
            .iter()
            .position(|name| *name == cx.theme.name)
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

fn select(state: &mut State, cx: &UpdateCx) -> Vec<Action> {
    match state.open {
        Some(Page::Accounts) => {
            let actions: Vec<Action> = cx
                .model
                .usage_accounts()
                .nth(state.cursor)
                .filter(|account| AccountSlot::for_id(account.id).is_some())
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
        Some(Page::Defaults) => {
            state.default_account = state
                .cursor
                .checked_sub(1)
                .and_then(|index| cx.model.session_accounts().nth(index))
                .map(|account| account.id);
            vec![Action::Effect(Effect::SavePrefs)]
        }
        _ => Vec::new(),
    }
}

fn count(page: Page, cx: &UpdateCx) -> usize {
    match page {
        Page::Accounts => cx.model.usage_accounts().count(),
        Page::Providers => ProviderId::ALL.len(),
        Page::Theme => cx.themes.len(),
        Page::Keybindings => cx.keymap.bindings().len(),
        Page::Defaults => cx.model.session_accounts().count() + 1,
        Page::Usage => usage_lines(cx.model).len(),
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
            let limit = count(page, cx).saturating_sub(1);
            match key.code {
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
                KeyCode::Up => state.cursor = state.cursor.saturating_sub(1).min(limit),
                KeyCode::Down => state.cursor = (state.cursor + 1).min(limit),
                KeyCode::Home => state.cursor = 0,
                KeyCode::End => state.cursor = limit,
                KeyCode::Enter => return vec![Action::Command(Command::new("settings.apply"))],
                KeyCode::Char('r') if matches!(page, Page::Usage | Page::Accounts) => {
                    return vec![Action::Command(Command::new("usage.refresh"))];
                }
                KeyCode::Char('a') if page == Page::Usage => {
                    return vec![Action::Command(Command::new("accounts.open"))];
                }
                _ => {}
            }
        }
        Msg::Mouse(mouse) => {
            let Some(page) = state.open else {
                return Vec::new();
            };
            let limit = count(page, cx).saturating_sub(1);
            match mouse.kind {
                MouseEventKind::ScrollUp => {
                    state.cursor = state.cursor.saturating_sub(3).min(limit)
                }
                MouseEventKind::ScrollDown => state.cursor = (state.cursor + 3).min(limit),
                MouseEventKind::Down(MouseButton::Left) => {
                    let inner = cx.layout.area.inner(Margin::new(1, 1));
                    let area = body(inner);
                    if count(page, cx) > 0 && ui::contains(area, mouse.column, mouse.row) {
                        let index = first_visible(state.cursor.min(limit), area)
                            + usize::from(mouse.row - area.y);
                        if index <= limit {
                            state.cursor = index;
                            if page != Page::Accounts {
                                return vec![Action::Command(Command::new("settings.apply"))];
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Msg::Paste(_) | Msg::Picked { .. } => {}
    }
    Vec::new()
}

fn usage_lines(model: &Model) -> Vec<String> {
    let mut rows = Vec::new();
    for account in model.usage_accounts() {
        let name = account.display_name();
        let state = model.usage.get(&account.id);
        let status = match state {
            Some(UsageState::Fresh(_)) => model.usage_read_at.get(&account.id).map_or_else(
                || "Fresh".into(),
                |at| {
                    format!(
                        "Fresh · read {} min ago",
                        (model.now - *at).num_minutes().max(0)
                    )
                },
            ),
            Some(UsageState::Stale { as_of, .. }) => format!(
                "Stale · read {} min ago",
                (model.now - *as_of).num_minutes().max(0)
            ),
            Some(UsageState::Unavailable(reason)) => reason.clone(),
            None => "No reading yet".into(),
        };
        rows.push(format!("{name}  ·  {status}"));
        for window in state.into_iter().flat_map(UsageState::windows) {
            let reset = window.resets_at.map_or_else(
                || "Reset time unavailable".to_owned(),
                |time| format!("Resets {} UTC", time.format("%Y-%m-%d %H:%M")),
            );
            rows.push(format!(
                "  {:<6} {:>3.0}% used  ·  {reset}",
                window.label, window.used_pct
            ));
        }
    }
    rows
}

fn lines(state: &State, page: Page, cx: &ViewCx) -> Vec<String> {
    match page {
        Page::Accounts => cx
            .model
            .usage_accounts()
            .map(|account| {
                let profile = match &account.profile {
                    Profile::Adopted => "CLI profile",
                    Profile::Isolated(_) => "Isolated profile",
                    Profile::ApiKey { .. } => "API key",
                };
                let identity = match (&account.identity, cx.model.usage.get(&account.id)) {
                    (Some(identity), _) => identity.email.as_str(),
                    (None, Some(UsageState::Unavailable(status))) => status.as_str(),
                    (None, Some(_)) => "Connected",
                    (None, None) => "Checking…",
                };
                format!("{}  ·  {identity}  ·  {profile}", account.display_name())
            })
            .collect(),
        Page::Providers => ProviderId::ALL
            .into_iter()
            .map(|provider| {
                let version = state
                    .versions
                    .get(&provider)
                    .map_or("Checking…", String::as_str);
                format!("{}  ·  {version}", provider.name())
            })
            .collect(),
        Page::Theme => cx
            .themes
            .iter()
            .map(|name| {
                if *name == cx.theme.name {
                    format!("{name}  ·  Active")
                } else {
                    name.clone()
                }
            })
            .collect(),
        Page::Keybindings => cx
            .keymap
            .bindings()
            .iter()
            .map(|binding| {
                let arg = binding.command.arg.as_deref().unwrap_or("");
                let when = binding
                    .when
                    .as_ref()
                    .map_or_else(String::new, |when| format!("when {when}"));
                format!(
                    "{:<18} {:<24} {:<4} {when}",
                    binding.key.to_string(),
                    binding.command.id,
                    arg
                )
            })
            .collect(),
        Page::Defaults => std::iter::once((None, "No preferred account".to_owned()))
            .chain(
                cx.model
                    .session_accounts()
                    .map(|account| (Some(account.id), account.display_name())),
            )
            .map(|(id, label)| {
                if id == state.default_account {
                    format!("{label}  ·  Default")
                } else {
                    label
                }
            })
            .collect(),
        Page::Usage => usage_lines(cx.model),
    }
}

pub fn view_overlay(state: &State, cx: &ViewCx, area: Rect, buf: &mut Buffer) {
    let Some(page) = state.open else {
        return;
    };
    let Some(inner) = ui::panel(area, buf, page.title(), cx.theme) else {
        return;
    };
    let area = body(inner);
    let hint = match page {
        Page::Theme | Page::Defaults => "Enter apply   ·   Tab next page   ·   Esc close",
        Page::Accounts => "Enter connect   ·   R refresh   ·   Tab next page   ·   Esc close",
        Page::Usage => "A accounts   ·   R refresh   ·   Tab next page   ·   Esc close",
        _ => "Tab next page   ·   Esc close",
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
    use crate::app::{Action, Effect, update};
    use crate::commands::Command;
    use crate::testing::{booted, press, render};
    use hl_core::{AccountSlot, EngineCommand, LoginMethod, Profile, UsageState};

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
        let mut state = booted(100, 30);
        press(&mut state, "alt+3");
        press(&mut state, "ctrl+u");
        let screen = render(&state);
        assert!(screen.contains("Claude main  ·  Fresh · read 0 min ago"));
        assert!(screen.contains("62% used") && screen.contains("21% used"));
        assert!(screen.contains("Resets 2026-11-29 14:10 UTC"));
        assert!(
            state
                .model
                .usage
                .values()
                .any(|usage| matches!(usage, UsageState::Stale { .. }))
        );
        assert!(screen.contains("Stale · read"));
        assert_eq!(
            press(&mut state, "r"),
            vec![Effect::Engine(EngineCommand::RefreshUsage {
                account: None
            })]
        );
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
            })
            .collect();
        let usage = AccountSlot::USAGE
            .into_iter()
            .map(|slot| (slot.id(), UsageState::Unavailable("Signed out".into())))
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
        for name in ["Codex Main", "Codex Alt", "Devin Main", "Devin Alt"] {
            assert!(screen.contains(name));
        }
        update(&mut state, Action::Command(Command::new("accounts.open")));
        press(&mut state, "end");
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

        update(&mut state, Action::Command(Command::new("accounts.open")));
        press(&mut state, "end");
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
}

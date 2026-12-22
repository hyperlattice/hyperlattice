use crate::ids::AccountId;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProviderId {
    Codex,
    Claude,
    Devin,
    Cursor,
    Pi,
}

impl ProviderId {
    pub const ALL: [ProviderId; 5] = [
        ProviderId::Codex,
        ProviderId::Claude,
        ProviderId::Devin,
        ProviderId::Cursor,
        ProviderId::Pi,
    ];

    pub fn name(self) -> &'static str {
        match self {
            ProviderId::Codex => "Codex",
            ProviderId::Claude => "Claude",
            ProviderId::Devin => "Devin",
            ProviderId::Cursor => "Cursor",
            ProviderId::Pi => "Pi",
        }
    }

    pub fn letter(self) -> char {
        match self {
            ProviderId::Codex => 'X',
            ProviderId::Claude => 'C',
            ProviderId::Devin => 'D',
            ProviderId::Cursor => 'R',
            ProviderId::Pi => 'P',
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            ProviderId::Codex => "codex",
            ProviderId::Claude => "claude",
            ProviderId::Devin => "devin",
            ProviderId::Cursor => "cursor",
            ProviderId::Pi => "pi",
        }
    }

    pub fn cli_binaries(self) -> &'static [&'static str] {
        match self {
            ProviderId::Codex => &["codex"],
            ProviderId::Claude => &["claude"],
            ProviderId::Devin => &["devin"],
            ProviderId::Cursor => &["cursor-agent", "agent"],
            ProviderId::Pi => &["pi"],
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim();
        Self::ALL
            .into_iter()
            .find(|provider| provider.slug().eq_ignore_ascii_case(trimmed))
    }

    pub fn login_methods(self) -> &'static [LoginMethod] {
        match self {
            ProviderId::Codex | ProviderId::Claude => &[
                LoginMethod::Browser,
                LoginMethod::Token,
                LoginMethod::Terminal,
                LoginMethod::Folder,
            ],
            ProviderId::Devin => &[
                LoginMethod::Browser,
                LoginMethod::Acp,
                LoginMethod::Token,
                LoginMethod::Terminal,
            ],
            ProviderId::Pi => &[],
            ProviderId::Cursor => &[
                LoginMethod::Browser,
                LoginMethod::Token,
                LoginMethod::Terminal,
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub email: String,
    pub plan: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    Adopted,
    Isolated(PathBuf),
    ApiKey { secret_ref: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LoginMethod {
    Browser,
    Acp,
    Terminal,
    Token,
    Folder,
}

impl LoginMethod {
    pub const ALL: [Self; 5] = [
        Self::Browser,
        Self::Acp,
        Self::Terminal,
        Self::Token,
        Self::Folder,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Acp => "acp",
            Self::Terminal => "terminal",
            Self::Token => "token",
            Self::Folder => "folder",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Browser => "Browser",
            Self::Acp => "ACP",
            Self::Terminal => "CLI",
            Self::Token => "API key",
            Self::Folder => "Folder",
        }
    }

    pub fn needs_input(self) -> bool {
        matches!(self, Self::Token | Self::Folder)
    }

    pub fn is_secret(self) -> bool {
        matches!(self, Self::Token)
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|method| method.id() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountSlot {
    CodexMain,
    CodexAlt,
    DevinMain,
    DevinAlt,
    ClaudeMain,
    CursorMain,
    PiMain,
}

impl AccountSlot {
    pub const ALL: [Self; 7] = [
        Self::CodexMain,
        Self::CodexAlt,
        Self::DevinMain,
        Self::DevinAlt,
        Self::ClaudeMain,
        Self::CursorMain,
        Self::PiMain,
    ];

    pub const USAGE: [Self; 4] = [
        Self::CodexMain,
        Self::CodexAlt,
        Self::DevinMain,
        Self::DevinAlt,
    ];

    pub const fn id(self) -> AccountId {
        AccountId::from_u128(match self {
            Self::CodexMain => 0x48594c01,
            Self::CodexAlt => 0x48594c02,
            Self::DevinMain => 0x48594c03,
            Self::DevinAlt => 0x48594c04,
            Self::ClaudeMain => 0x48594c05,
            Self::CursorMain => 0x48594c06,
            Self::PiMain => 0x48594c07,
        })
    }

    pub fn for_id(id: AccountId) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.id() == id)
    }

    pub fn provider(self) -> ProviderId {
        match self {
            Self::CodexMain | Self::CodexAlt => ProviderId::Codex,
            Self::DevinMain | Self::DevinAlt => ProviderId::Devin,
            Self::ClaudeMain => ProviderId::Claude,
            Self::CursorMain => ProviderId::Cursor,
            Self::PiMain => ProviderId::Pi,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CodexMain
            | Self::DevinMain
            | Self::ClaudeMain
            | Self::CursorMain
            | Self::PiMain => "Main",
            Self::CodexAlt | Self::DevinAlt => "Alt",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::CodexMain => "codex-main",
            Self::CodexAlt => "codex-alt",
            Self::DevinMain => "devin-main",
            Self::DevinAlt => "devin-alt",
            Self::ClaudeMain => "claude-main",
            Self::CursorMain => "cursor-main",
            Self::PiMain => "pi-main",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub provider: ProviderId,
    pub label: String,
    pub identity: Option<Identity>,
    pub profile: Profile,
    #[serde(default)]
    pub login: Vec<LoginMethod>,
    #[serde(default)]
    pub removable: bool,
}

impl Account {
    pub fn badge(&self) -> String {
        let mut badge = String::from(self.provider.letter());
        badge.extend(self.label.chars().next().map(|c| c.to_ascii_lowercase()));
        badge
    }

    pub fn display_name(&self) -> String {
        format!("{} {}", self.provider.name(), self.label)
    }

    pub fn slug(&self) -> String {
        let mut out = String::from(self.provider.slug());
        out.push('-');
        let mut last_dash = true;
        for ch in self.label.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if !last_dash {
                out.push('-');
                last_dash = true;
            }
        }
        while out.ends_with('-') {
            out.pop();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_is_provider_letter_and_label_initial() {
        let account = Account {
            id: AccountId::from_u128(1),
            provider: ProviderId::Codex,
            label: "Work".into(),
            identity: None,
            profile: Profile::Adopted,
            login: Vec::new(),
            removable: false,
        };
        assert_eq!(account.badge(), "Xw");
        assert_eq!(account.display_name(), "Codex Work");
        assert_eq!(account.slug(), "codex-work");
    }

    #[test]
    fn cursor_provider_and_slot_metadata() {
        assert_eq!(ProviderId::parse("cursor"), Some(ProviderId::Cursor));
        assert_eq!(ProviderId::parse("CURSOR"), Some(ProviderId::Cursor));
        assert_eq!(ProviderId::Cursor.name(), "Cursor");
        assert_eq!(ProviderId::Cursor.slug(), "cursor");
        assert_eq!(ProviderId::Cursor.letter(), 'R');
        assert_eq!(
            ProviderId::Cursor.cli_binaries(),
            &["cursor-agent", "agent"]
        );
        assert_eq!(AccountSlot::CursorMain.provider(), ProviderId::Cursor);
        assert_eq!(AccountSlot::CursorMain.slug(), "cursor-main");
        assert_eq!(
            AccountSlot::for_id(AccountSlot::CursorMain.id()),
            Some(AccountSlot::CursorMain)
        );
    }
}

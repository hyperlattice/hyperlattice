use crate::ids::AccountId;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ProviderId {
    Codex,
    Claude,
    Devin,
}

impl ProviderId {
    pub const ALL: [ProviderId; 3] = [ProviderId::Codex, ProviderId::Claude, ProviderId::Devin];

    pub fn name(self) -> &'static str {
        match self {
            ProviderId::Codex => "Codex",
            ProviderId::Claude => "Claude",
            ProviderId::Devin => "Devin",
        }
    }

    pub fn letter(self) -> char {
        match self {
            ProviderId::Codex => 'X',
            ProviderId::Claude => 'C',
            ProviderId::Devin => 'D',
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
    Terminal,
    Token,
    Folder,
}

impl LoginMethod {
    pub fn id(self) -> &'static str {
        match self {
            Self::Browser => "browser",
            Self::Terminal => "terminal",
            Self::Token => "token",
            Self::Folder => "folder",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Browser, Self::Terminal, Self::Token, Self::Folder]
            .into_iter()
            .find(|method| method.id() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountSlot {
    CodexMain,
    CodexAlt,
    DevinMain,
    DevinAlt,
    ClaudeMain,
}

impl AccountSlot {
    pub const ALL: [Self; 5] = [
        Self::CodexMain,
        Self::CodexAlt,
        Self::DevinMain,
        Self::DevinAlt,
        Self::ClaudeMain,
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
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CodexMain | Self::DevinMain | Self::ClaudeMain => "Main",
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
        };
        assert_eq!(account.badge(), "Xw");
        assert_eq!(account.display_name(), "Codex Work");
    }
}

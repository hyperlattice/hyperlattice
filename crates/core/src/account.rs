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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub provider: ProviderId,
    pub label: String,
    pub identity: Option<Identity>,
    pub profile: Profile,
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
        };
        assert_eq!(account.badge(), "Xw");
        assert_eq!(account.display_name(), "Codex Work");
    }
}

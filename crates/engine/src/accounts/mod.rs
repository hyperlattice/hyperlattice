mod codex;
mod devin;

use hl_core::{Account, AccountSlot, Identity, LoginMethod, Profile, ProviderId, UsageWindow};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::timeout;

const READ_TIMEOUT: Duration = Duration::from_secs(25);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const HOMES_FILE: &str = "accounts.toml";

pub type Link = Box<dyn Fn(String) + Send + Sync>;

pub(crate) struct Reading {
    pub identity: Option<Identity>,
    pub windows: Vec<UsageWindow>,
}

pub(crate) enum Failure {
    SignedOut,
    Unavailable(&'static str),
}

impl Failure {
    pub fn message(&self) -> &'static str {
        match self {
            Self::SignedOut => "Signed out",
            Self::Unavailable(reason) => reason,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Profiles {
    pub data: PathBuf,
    pub adopt: bool,
    homes: HashMap<AccountSlot, PathBuf>,
}

impl Profiles {
    pub fn load(data: PathBuf, adopt: bool) -> Self {
        let homes = std::fs::read_to_string(data.join(HOMES_FILE))
            .ok()
            .and_then(|text| toml::from_str::<BTreeMap<String, PathBuf>>(&text).ok())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(slug, home)| {
                let slot = AccountSlot::ALL
                    .into_iter()
                    .find(|slot| slot.slug() == slug)?;
                Some((slot, home))
            })
            .collect();
        Self { data, adopt, homes }
    }

    pub fn set_home(&mut self, slot: AccountSlot, home: PathBuf) -> std::io::Result<()> {
        self.homes.insert(slot, home);
        let homes: BTreeMap<&str, &PathBuf> = self
            .homes
            .iter()
            .map(|(slot, home)| (slot.slug(), home))
            .collect();
        let text = toml::to_string(&homes).map_err(std::io::Error::other)?;
        std::fs::create_dir_all(&self.data)?;
        std::fs::write(self.data.join(HOMES_FILE), text)
    }

    pub fn isolated(&self, slot: AccountSlot) -> PathBuf {
        self.data.join("accounts").join(slot.slug())
    }

    pub fn directory(&self, slot: AccountSlot) -> PathBuf {
        if let Some(home) = self.homes.get(&slot) {
            return home.clone();
        }
        let isolated = self.isolated(slot);
        if slot == AccountSlot::CodexAlt
            && self.adopt
            && !isolated.join(login_name(slot)).exists()
            && let Some(alt) = dirs::home_dir()
                .map(|home| home.join(".codex-alt"))
                .filter(|alt| alt.join("auth.json").is_file())
        {
            return alt;
        }
        isolated
    }

    pub fn login_file(&self, slot: AccountSlot) -> PathBuf {
        self.directory(slot).join(login_name(slot))
    }

    pub fn adopted(&self, slot: AccountSlot) -> bool {
        slot == AccountSlot::ClaudeMain
            || (self.adopt
                && matches!(slot, AccountSlot::CodexMain | AccountSlot::DevinMain)
                && !self.homes.contains_key(&slot)
                && !self.login_file(slot).exists())
    }

    pub fn codex_store(&self, slot: AccountSlot) -> Option<PathBuf> {
        if self.adopted(slot) {
            std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        } else {
            Some(self.directory(slot))
        }
    }

    pub fn devin_key(&self, slot: AccountSlot) -> Option<String> {
        (!self.adopted(slot))
            .then(|| devin::stored_key(&self.login_file(slot)))
            .flatten()
    }

    pub fn account(&self, slot: AccountSlot, identity: Option<Identity>) -> Account {
        Account {
            id: slot.id(),
            provider: slot.provider(),
            label: slot.label().to_owned(),
            identity,
            profile: if self.adopted(slot) {
                Profile::Adopted
            } else {
                Profile::Isolated(self.directory(slot))
            },
            login: match slot.provider() {
                ProviderId::Codex => {
                    vec![
                        LoginMethod::Terminal,
                        LoginMethod::Browser,
                        LoginMethod::Folder,
                    ]
                }
                ProviderId::Devin => {
                    vec![
                        LoginMethod::Terminal,
                        LoginMethod::Browser,
                        LoginMethod::Token,
                    ]
                }
                ProviderId::Claude => Vec::new(),
            },
        }
    }
}

fn login_name(slot: AccountSlot) -> &'static str {
    match slot.provider() {
        ProviderId::Codex => "auth.json",
        ProviderId::Devin => "credentials.toml",
        ProviderId::Claude => ".credentials.json",
    }
}

pub fn devin_cli_credentials() -> Option<PathBuf> {
    devin::default_credentials().ok()
}

pub(crate) async fn read(profiles: &Profiles, slot: AccountSlot) -> Result<Reading, Failure> {
    let adopted = profiles.adopted(slot);
    if !adopted && !profiles.login_file(slot).exists() {
        return Err(Failure::SignedOut);
    }
    timeout(READ_TIMEOUT, async {
        match slot.provider() {
            ProviderId::Codex => codex::read((!adopted).then(|| profiles.directory(slot))).await,
            ProviderId::Devin => {
                devin::read(if adopted {
                    devin::default_credentials()?
                } else {
                    profiles.login_file(slot)
                })
                .await
            }
            ProviderId::Claude => Err(Failure::Unavailable("Usage is not available")),
        }
    })
    .await
    .unwrap_or(Err(Failure::Unavailable("Usage request timed out")))
}

pub async fn sign_in(
    profiles: &Profiles,
    slot: AccountSlot,
    link: Link,
) -> Result<(), &'static str> {
    let directory = if profiles.adopted(slot) {
        profiles.isolated(slot)
    } else {
        profiles.directory(slot)
    };
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| "Could not create the account profile")?;
    timeout(LOGIN_TIMEOUT, async {
        match slot.provider() {
            ProviderId::Codex => codex::login(directory, link).await,
            ProviderId::Devin => devin::login(&directory, link).await,
            ProviderId::Claude => Err("Sign in with Claude Code"),
        }
    })
    .await
    .unwrap_or(Err("Browser sign-in timed out"))
}

pub async fn save_token(
    profiles: &Profiles,
    slot: AccountSlot,
    token: &str,
) -> Result<(), &'static str> {
    if slot.provider() != ProviderId::Devin {
        return Err("This account does not take a token");
    }
    let directory = if profiles.adopted(slot) {
        profiles.isolated(slot)
    } else {
        profiles.directory(slot)
    };
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| "Could not create the account profile")?;
    devin::save_token(&directory, token.trim()).await
}

pub fn check_codex_home(path: &Path) -> Result<PathBuf, &'static str> {
    if !path.is_dir() {
        return Err("That folder does not exist");
    }
    if !path.join("auth.json").is_file() && !path.join("config.toml").is_file() {
        return Err("That folder is not a Codex home. It has no auth.json or config.toml");
    }
    Ok(path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_codex_home_survives_a_reload() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("auth.json"), "{}").unwrap();
        let mut profiles = Profiles::load(data.path().to_owned(), false);
        assert_eq!(
            profiles.directory(AccountSlot::CodexAlt),
            data.path().join("accounts").join("codex-alt")
        );
        let checked = check_codex_home(home.path()).unwrap();
        profiles.set_home(AccountSlot::CodexAlt, checked).unwrap();
        let reloaded = Profiles::load(data.path().to_owned(), false);
        assert_eq!(reloaded.directory(AccountSlot::CodexAlt), home.path());
        assert_eq!(
            reloaded.codex_store(AccountSlot::CodexAlt),
            Some(home.path().to_owned())
        );
        assert!(check_codex_home(data.path()).is_err());
    }

    #[test]
    fn claude_uses_the_cli_profile_and_has_no_usage_login() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let account = profiles.account(AccountSlot::ClaudeMain, None);
        assert_eq!(account.profile, Profile::Adopted);
        assert!(account.login.is_empty());
        let devin = profiles.account(AccountSlot::DevinAlt, None);
        assert!(devin.login.contains(&LoginMethod::Token));
    }
}

mod claude;
mod codex;
pub(crate) mod cursor;
mod devin;

use hl_core::{Account, AccountId, AccountSlot, Identity, Profile, ProviderId, UsageWindow};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::time::timeout;

const READ_TIMEOUT: Duration = Duration::from_secs(25);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const HOMES_FILE: &str = "accounts.toml";

pub type Link = Box<dyn Fn(String) + Send + Sync>;

pub struct Reading {
    pub identity: Option<Identity>,
    pub windows: Vec<UsageWindow>,
}

#[derive(Debug)]
pub enum Failure {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRecord {
    pub id: AccountId,
    pub slug: String,
    pub provider: ProviderId,
    pub label: String,
    pub custom: bool,
    pub home: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct StoredAccounts {
    #[serde(default)]
    account: Vec<StoredAccount>,
}

#[derive(Serialize, Deserialize)]
struct StoredAccount {
    id: AccountId,
    slug: String,
    provider: ProviderId,
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Profiles {
    pub data: PathBuf,
    pub adopt: bool,
    accounts: Vec<AccountRecord>,
}

impl Profiles {
    pub fn load(data: PathBuf, adopt: bool) -> Self {
        let mut accounts: Vec<AccountRecord> = AccountSlot::ALL
            .into_iter()
            .map(|slot| AccountRecord {
                id: slot.id(),
                slug: slot.slug().to_owned(),
                provider: slot.provider(),
                label: slot.label().to_owned(),
                custom: false,
                home: None,
            })
            .collect();
        if let Ok(text) = std::fs::read_to_string(data.join(HOMES_FILE))
            && let Ok(table) = text.parse::<toml::Table>()
        {
            for (key, value) in &table {
                if let Some(path) = value.as_str()
                    && let Some(record) = accounts.iter_mut().find(|entry| entry.slug == *key)
                {
                    record.home = Some(PathBuf::from(path));
                }
            }
            if let Ok(stored) = toml::from_str::<StoredAccounts>(&text) {
                for entry in stored.account {
                    if let Some(existing) = accounts.iter_mut().find(|known| known.id == entry.id) {
                        existing.home = entry.home;
                    } else if !accounts.iter().any(|known| known.slug == entry.slug) {
                        accounts.push(AccountRecord {
                            id: entry.id,
                            slug: entry.slug,
                            provider: entry.provider,
                            label: entry.label,
                            custom: true,
                            home: entry.home,
                        });
                    }
                }
            }
        }
        Self {
            data,
            adopt,
            accounts,
        }
    }

    fn save(&self) -> std::io::Result<()> {
        let account: Vec<StoredAccount> = self
            .accounts
            .iter()
            .filter(|entry| entry.custom || entry.home.is_some())
            .map(|entry| StoredAccount {
                id: entry.id,
                slug: entry.slug.clone(),
                provider: entry.provider,
                label: entry.label.clone(),
                home: entry.home.clone(),
            })
            .collect();
        let text = toml::to_string(&StoredAccounts { account }).map_err(std::io::Error::other)?;
        std::fs::create_dir_all(&self.data)?;
        let mut file = tempfile::NamedTempFile::new_in(&self.data)?;
        file.write_all(text.as_bytes())?;
        file.persist(self.data.join(HOMES_FILE))
            .map_err(|error| error.error)?;
        Ok(())
    }

    pub fn accounts(&self) -> &[AccountRecord] {
        &self.accounts
    }

    pub fn get(&self, id: AccountId) -> Option<&AccountRecord> {
        self.accounts.iter().find(|entry| entry.id == id)
    }

    pub fn by_slug(&self, slug: &str) -> Option<&AccountRecord> {
        self.accounts
            .iter()
            .find(|entry| entry.slug.eq_ignore_ascii_case(slug))
    }

    pub fn suggest_label(&self, provider: ProviderId) -> String {
        let taken = |candidate: &str| {
            self.accounts.iter().any(|entry| {
                entry.provider == provider && entry.label.eq_ignore_ascii_case(candidate)
            })
        };
        if !taken("Alt") {
            return "Alt".into();
        }
        let mut index = 2usize;
        loop {
            let candidate = format!("Account {index}");
            if !taken(&candidate) {
                return candidate;
            }
            index += 1;
        }
    }

    pub fn add(
        &mut self,
        provider: ProviderId,
        label: String,
        home: Option<PathBuf>,
    ) -> std::io::Result<AccountRecord> {
        let label = label.trim().to_owned();
        let label = if label.is_empty() {
            self.suggest_label(provider)
        } else {
            label
        };
        let base_slug = slug_for(provider, &label);
        let mut slug = base_slug.clone();
        let mut suffix = 2usize;
        while self
            .accounts
            .iter()
            .any(|entry| entry.slug.eq_ignore_ascii_case(&slug))
        {
            slug = format!("{base_slug}-{suffix}");
            suffix += 1;
        }
        let record = AccountRecord {
            id: AccountId::random(),
            slug,
            provider,
            label,
            custom: true,
            home,
        };
        self.accounts.push(record.clone());
        self.save()?;
        Ok(record)
    }

    pub fn remove(&mut self, id: AccountId) -> std::io::Result<Option<AccountRecord>> {
        let Some(index) = self
            .accounts
            .iter()
            .position(|entry| entry.id == id && entry.custom)
        else {
            return Ok(None);
        };
        let removed = self.accounts.remove(index);
        self.save()?;
        Ok(Some(removed))
    }

    pub fn set_home(&mut self, id: AccountId, home: PathBuf) -> std::io::Result<()> {
        if let Some(entry) = self.accounts.iter_mut().find(|entry| entry.id == id) {
            entry.home = Some(home);
            self.save()?;
        }
        Ok(())
    }

    fn isolated(&self, id: AccountId) -> Option<PathBuf> {
        let record = self.get(id)?;
        Some(self.data.join("accounts").join(&record.slug))
    }

    pub fn directory(&self, id: AccountId) -> Option<PathBuf> {
        let record = self.get(id)?;
        if let Some(home) = &record.home {
            return Some(home.clone());
        }
        let isolated = self.data.join("accounts").join(&record.slug);
        if id == AccountSlot::CodexAlt.id()
            && self.adopt
            && !isolated.join(login_name(record.provider)).exists()
            && let Some(alt) = dirs::home_dir()
                .map(|home| home.join(".codex-alt"))
                .filter(|alt| alt.join("auth.json").is_file())
        {
            return Some(alt);
        }
        Some(isolated)
    }

    fn login_file(&self, id: AccountId) -> Option<PathBuf> {
        let record = self.get(id)?;
        Some(self.directory(id)?.join(login_name(record.provider)))
    }

    fn has_isolated_login(&self, id: AccountId) -> bool {
        let Some(record) = self.get(id) else {
            return false;
        };
        let Some(dir) = self.directory(id) else {
            return false;
        };
        match record.provider {
            ProviderId::Claude => claude::has_login(&dir),
            ProviderId::Cursor => cursor::has_login(&dir),
            ProviderId::Pi => false,
            ProviderId::Codex | ProviderId::Devin => dir.join(login_name(record.provider)).exists(),
        }
    }

    pub fn adopted(&self, id: AccountId) -> bool {
        let Some(record) = self.get(id) else {
            return false;
        };
        if record.custom || record.home.is_some() {
            return false;
        }
        self.adopt
            && matches!(
                AccountSlot::for_id(id),
                Some(
                    AccountSlot::CodexMain
                        | AccountSlot::DevinMain
                        | AccountSlot::ClaudeMain
                        | AccountSlot::CursorMain
                        | AccountSlot::PiMain
                )
            )
            && !self.has_isolated_login(id)
    }

    pub fn codex_store(&self, id: AccountId) -> Option<PathBuf> {
        let record = self.get(id)?;
        if record.provider != ProviderId::Codex {
            return None;
        }
        if self.adopted(id) {
            std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".codex")))
        } else {
            self.directory(id)
        }
    }

    pub fn claude_store(&self, id: AccountId) -> Option<PathBuf> {
        let record = self.get(id)?;
        if record.provider != ProviderId::Claude {
            return None;
        }
        if self.adopted(id) {
            std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|home| home.join(".claude")))
        } else {
            self.directory(id)
        }
    }

    pub fn claude_api_key(&self, id: AccountId) -> Option<String> {
        let record = self.get(id)?;
        if record.provider != ProviderId::Claude || self.adopted(id) {
            return None;
        }
        claude::stored_api_key(&self.directory(id)?)
    }

    pub fn cursor_api_key(&self, id: AccountId) -> Option<String> {
        let record = self.get(id)?;
        if record.provider != ProviderId::Cursor || self.adopted(id) {
            return None;
        }
        cursor::stored_api_key(&self.directory(id)?)
    }

    pub fn devin_key(&self, id: AccountId) -> Option<String> {
        let record = self.get(id)?;
        if record.provider != ProviderId::Devin || self.adopted(id) {
            return None;
        }
        devin::stored_key(&self.login_file(id)?)
    }

    pub fn credentials_present(&self, id: AccountId) -> bool {
        let Some(record) = self.get(id) else {
            return false;
        };
        if !self.adopted(id) {
            return self.has_isolated_login(id);
        }
        match record.provider {
            ProviderId::Codex => self
                .codex_store(id)
                .is_some_and(|dir| dir.join("auth.json").is_file()),
            ProviderId::Devin => devin::default_credentials()
                .ok()
                .is_some_and(|path| path.is_file()),
            ProviderId::Claude => self
                .claude_store(id)
                .is_some_and(|dir| claude::has_login(&dir)),
            ProviderId::Cursor => cursor::has_default_credentials(),
            ProviderId::Pi => false,
        }
    }

    pub fn account(&self, id: AccountId, identity: Option<Identity>) -> Option<Account> {
        let record = self.get(id)?;
        let profile = if self.adopted(id) {
            Profile::Adopted
        } else if self.claude_api_key(id).is_some() || self.cursor_api_key(id).is_some() {
            Profile::ApiKey {
                secret_ref: record.slug.clone(),
            }
        } else {
            Profile::Isolated(self.directory(id)?)
        };
        Some(Account {
            id: record.id,
            provider: record.provider,
            label: record.label.clone(),
            identity,
            profile,
            login: record.provider.login_methods().to_vec(),
            removable: record.custom,
        })
    }

    pub fn target_directory(&self, id: AccountId) -> Option<PathBuf> {
        if self.adopted(id) {
            self.isolated(id)
        } else {
            self.directory(id)
        }
    }
}

fn slug_for(provider: ProviderId, label: &str) -> String {
    let mut out = String::from(provider.slug());
    out.push('-');
    let mut last_dash = true;
    for ch in label.chars() {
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
    if out == provider.slug() {
        out.push_str("-account");
    }
    out
}

fn login_name(provider: ProviderId) -> &'static str {
    match provider {
        ProviderId::Codex | ProviderId::Pi => "auth.json",
        ProviderId::Devin => "credentials.toml",
        ProviderId::Claude | ProviderId::Cursor => ".credentials.json",
    }
}

pub fn devin_cli_credentials() -> Option<PathBuf> {
    devin::default_credentials().ok()
}

pub enum AccountInspection {
    SignedIn { identity: Option<Identity> },
    SignedOut,
    Unavailable(&'static str),
}

pub async fn inspect(profiles: &Profiles, id: AccountId) -> AccountInspection {
    match read(profiles, id).await {
        Ok(reading) => AccountInspection::SignedIn {
            identity: reading.identity,
        },
        Err(Failure::SignedOut) => AccountInspection::SignedOut,
        Err(Failure::Unavailable(reason)) => AccountInspection::Unavailable(reason),
    }
}

pub(crate) async fn read(profiles: &Profiles, id: AccountId) -> Result<Reading, Failure> {
    let Some(record) = profiles.get(id) else {
        return Err(Failure::Unavailable("Account not found"));
    };
    let adopted = profiles.adopted(id);
    if !adopted && !profiles.has_isolated_login(id) {
        return Err(Failure::SignedOut);
    }
    if matches!(record.provider, ProviderId::Claude | ProviderId::Cursor)
        && adopted
        && !profiles.adopt
    {
        return Err(Failure::SignedOut);
    }
    let directory = profiles.directory(id);
    let login_file = profiles.login_file(id);
    let claude_key = profiles.claude_api_key(id);
    let cursor_key = profiles.cursor_api_key(id);
    let provider = record.provider;
    timeout(READ_TIMEOUT, async {
        match provider {
            ProviderId::Codex => codex::read((!adopted).then_some(directory).flatten()).await,
            ProviderId::Devin => {
                devin::read(
                    if adopted {
                        devin::default_credentials()?
                    } else {
                        login_file.ok_or(Failure::Unavailable("Devin profile unavailable"))?
                    },
                    adopted,
                )
                .await
            }
            ProviderId::Claude => {
                claude::read(
                    (!adopted).then_some(directory).flatten(),
                    claude_key.as_deref(),
                )
                .await
            }
            ProviderId::Cursor => cursor::read(cursor_key.as_deref(), !adopted).await,
            ProviderId::Pi => Err(Failure::Unavailable("Pi usage is managed by Pi")),
        }
    })
    .await
    .unwrap_or(Err(Failure::Unavailable("Usage request timed out")))
}

pub async fn sign_in(profiles: &Profiles, id: AccountId, link: Link) -> Result<(), &'static str> {
    let record = profiles.get(id).ok_or("Account not found")?;
    let directory = profiles
        .target_directory(id)
        .ok_or("Could not resolve the account profile")?;
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| "Could not create the account profile")?;
    let provider = record.provider;
    timeout(LOGIN_TIMEOUT, async {
        match provider {
            ProviderId::Codex => codex::login(directory, link).await,
            ProviderId::Devin => devin::login(&directory, link).await,
            ProviderId::Claude => Err("Sign in to Claude using the browser CLI flow"),
            ProviderId::Cursor => Err("Sign in to Cursor using the browser CLI flow"),
            ProviderId::Pi => Err("Sign in through Pi"),
        }
    })
    .await
    .unwrap_or(Err("Browser sign-in timed out"))
}

pub async fn acp_sign_in(profiles: &Profiles, id: AccountId) -> Result<(), &'static str> {
    let record = profiles.get(id).ok_or("Account not found")?;
    if record.provider != ProviderId::Devin {
        return Err("This provider does not use ACP sign-in");
    }
    let target = if profiles.adopted(id) {
        None
    } else {
        let dir = profiles
            .directory(id)
            .ok_or("Could not resolve the account profile")?;
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|_| "Could not create the account profile")?;
        Some(dir)
    };
    timeout(LOGIN_TIMEOUT, devin::acp_login(target))
        .await
        .unwrap_or(Err("ACP sign-in timed out"))
}

pub async fn save_token(
    profiles: &Profiles,
    id: AccountId,
    token: &str,
) -> Result<(), &'static str> {
    let record = profiles.get(id).ok_or("Account not found")?;
    let directory = profiles
        .target_directory(id)
        .ok_or("Could not resolve the account profile")?;
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| "Could not create the account profile")?;
    match record.provider {
        ProviderId::Devin => devin::save_token(&directory, token.trim()).await,
        ProviderId::Claude => claude::save_api_key(&directory, token.trim()).await,
        ProviderId::Cursor => cursor::save_api_key(&directory, token.trim()).await,
        ProviderId::Pi => Err("Manage credentials through Pi"),
        ProviderId::Codex => codex::save_api_key(directory, token.trim()).await,
    }
}

pub fn check_home(provider: ProviderId, path: &Path) -> Result<PathBuf, &'static str> {
    match provider {
        ProviderId::Codex => check_codex_home(path),
        ProviderId::Claude => claude::check_home(path),
        ProviderId::Devin => Err("Devin accounts do not use a profile folder"),
        ProviderId::Cursor => Err("Cursor accounts do not use a profile folder"),
        ProviderId::Pi => Err("Manage profiles through Pi"),
    }
}

fn check_codex_home(path: &Path) -> Result<PathBuf, &'static str> {
    if !path.is_dir() {
        return Err("That folder does not exist");
    }
    if !path.join("auth.json").is_file() && !path.join("config.toml").is_file() {
        return Err("That folder is not a Codex home. It has no auth.json or config.toml");
    }
    Ok(path.to_owned())
}

pub fn sign_out(profiles: &Profiles, id: AccountId) -> Result<bool, &'static str> {
    let record = profiles.get(id).ok_or("Account not found")?;
    if profiles.adopted(id) {
        return Ok(false);
    }
    let Some(dir) = profiles.directory(id) else {
        return Ok(false);
    };
    let managed = profiles.data.join("accounts");
    if !dir.starts_with(&managed) {
        return Ok(false);
    }
    let result = match record.provider {
        ProviderId::Claude => claude::clear_credentials(&dir),
        ProviderId::Cursor => cursor::clear_credentials(&dir),
        ProviderId::Pi => return Ok(false),
        ProviderId::Codex | ProviderId::Devin => {
            let file = dir.join(login_name(record.provider));
            if file.exists() {
                std::fs::remove_file(file)
            } else {
                Ok(())
            }
        }
    };
    result
        .map(|()| true)
        .map_err(|_| "Could not clear the saved credentials")
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::LoginMethod;

    #[test]
    fn a_saved_codex_home_survives_a_reload() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("auth.json"), "{}").unwrap();
        let mut profiles = Profiles::load(data.path().to_owned(), false);
        assert_eq!(
            profiles.directory(AccountSlot::CodexAlt.id()),
            Some(data.path().join("accounts").join("codex-alt"))
        );
        let checked = check_codex_home(home.path()).unwrap();
        profiles
            .set_home(AccountSlot::CodexAlt.id(), checked)
            .unwrap();
        let reloaded = Profiles::load(data.path().to_owned(), false);
        assert_eq!(
            reloaded.directory(AccountSlot::CodexAlt.id()),
            Some(home.path().to_owned())
        );
        assert_eq!(
            reloaded.codex_store(AccountSlot::CodexAlt.id()),
            Some(home.path().to_owned())
        );
        assert!(check_codex_home(data.path()).is_err());
    }

    #[test]
    fn loads_legacy_flat_accounts_toml() {
        let data = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let toml = format!("codex-alt = {:?}\n", home.path().to_string_lossy().as_ref());
        std::fs::write(data.path().join(HOMES_FILE), toml).unwrap();
        let reloaded = Profiles::load(data.path().to_owned(), false);
        assert_eq!(
            reloaded.directory(AccountSlot::CodexAlt.id()),
            Some(home.path().to_owned())
        );
    }

    #[test]
    fn adding_and_removing_custom_accounts_persists_across_reloads() {
        let data = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(data.path().to_owned(), false);
        let claude = profiles
            .add(ProviderId::Claude, "Work".into(), None)
            .unwrap();
        assert_eq!(claude.slug, "claude-work");
        assert!(claude.custom);
        assert!(!profiles.adopted(claude.id));
        let account = profiles.account(claude.id, None).unwrap();
        assert!(account.removable);
        assert!(account.login.contains(&LoginMethod::Browser));
        assert!(account.login.contains(&LoginMethod::Token));

        let dup = profiles
            .add(ProviderId::Claude, "Work".into(), None)
            .unwrap();
        assert_eq!(dup.slug, "claude-work-2");

        let reloaded = Profiles::load(data.path().to_owned(), false);
        assert_eq!(reloaded.get(claude.id).unwrap().label, "Work");
        assert_eq!(reloaded.get(dup.id).unwrap().slug, "claude-work-2");

        let mut reloaded = reloaded;
        assert!(
            reloaded
                .remove(AccountSlot::ClaudeMain.id())
                .unwrap()
                .is_none()
        );
        assert!(reloaded.remove(claude.id).unwrap().is_some());
        let after = Profiles::load(data.path().to_owned(), false);
        assert!(after.get(claude.id).is_none());
        assert!(after.get(dup.id).is_some());
    }

    #[test]
    fn an_explicit_data_dir_does_not_adopt_the_claude_cli_profile() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        assert!(!profiles.adopted(AccountSlot::ClaudeMain.id()));
    }

    #[test]
    fn credentials_present_tracks_isolated_profile_files() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let codex = AccountSlot::CodexAlt.id();
        assert!(!profiles.credentials_present(codex));
        let dir = profiles.directory(codex).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("auth.json"), "{}").unwrap();
        assert!(profiles.credentials_present(codex));
    }

    #[test]
    fn all_providers_expose_their_proper_login_methods() {
        let data = tempfile::tempdir().unwrap();
        let profiles = Profiles::load(data.path().to_owned(), false);
        let claude = profiles
            .account(AccountSlot::ClaudeMain.id(), None)
            .unwrap();
        assert!(matches!(claude.profile, Profile::Isolated(_)));
        assert!(claude.login.contains(&LoginMethod::Browser));
        assert!(claude.login.contains(&LoginMethod::Token));
        let codex = profiles.account(AccountSlot::CodexAlt.id(), None).unwrap();
        assert!(codex.login.contains(&LoginMethod::Browser));
        assert!(codex.login.contains(&LoginMethod::Token));
        let devin = profiles.account(AccountSlot::DevinAlt.id(), None).unwrap();
        assert!(devin.login.contains(&LoginMethod::Browser));
        assert!(devin.login.contains(&LoginMethod::Acp));
        assert!(devin.login.contains(&LoginMethod::Token));
        let cursor = profiles
            .account(AccountSlot::CursorMain.id(), None)
            .unwrap();
        assert!(cursor.login.contains(&LoginMethod::Browser));
        assert!(cursor.login.contains(&LoginMethod::Token));
        assert!(cursor.login.contains(&LoginMethod::Terminal));
    }

    #[tokio::test]
    async fn claude_api_key_account_saves_and_signs_out_cleanly() {
        let data = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(data.path().to_owned(), false);
        let record = profiles
            .add(ProviderId::Claude, "API".into(), None)
            .unwrap();
        save_token(&profiles, record.id, "sk-ant-test-key")
            .await
            .unwrap();
        assert_eq!(
            profiles.claude_api_key(record.id).as_deref(),
            Some("sk-ant-test-key")
        );
        let account = profiles.account(record.id, None).unwrap();
        assert!(matches!(account.profile, Profile::ApiKey { .. }));
        assert!(sign_out(&profiles, record.id).unwrap());
        assert!(profiles.claude_api_key(record.id).is_none());
    }

    #[tokio::test]
    async fn cursor_api_key_account_saves_and_signs_out_cleanly() {
        let data = tempfile::tempdir().unwrap();
        let mut profiles = Profiles::load(data.path().to_owned(), false);
        let record = profiles
            .add(ProviderId::Cursor, "Work".into(), None)
            .unwrap();
        assert_eq!(record.slug, "cursor-work");
        assert!(!profiles.credentials_present(record.id));
        save_token(&profiles, record.id, "key_cursor_test_123")
            .await
            .unwrap();
        assert!(profiles.credentials_present(record.id));
        assert_eq!(
            profiles.cursor_api_key(record.id).as_deref(),
            Some("key_cursor_test_123")
        );
        let account = profiles.account(record.id, None).unwrap();
        assert!(matches!(account.profile, Profile::ApiKey { .. }));
        assert!(sign_out(&profiles, record.id).unwrap());
        assert!(profiles.cursor_api_key(record.id).is_none());
        assert!(!profiles.credentials_present(record.id));
    }
}

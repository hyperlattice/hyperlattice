//! What a person can configure, kept in `daemon.toml` in the config folder.

use crate::policy::DenyList;
use crate::protocol::Freedom;
use hl_core::{MachineId, SessionId, WorktreeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;

/// Who may see a worktree's changes. Only paired machines and members of the same hub
/// organization ever see anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sharing {
    #[default]
    Off,
    /// Machines in a loop on the worktree's repository.
    Loop,
    /// Every paired machine and every member of the organization.
    Org,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Shown to peers. Defaults to the host name.
    pub machine_name: Option<String>,
    /// Your name, shown to peers.
    pub person: Option<String>,
    /// Listens for paired machines through Tailscale and SSH. Off by default.
    pub accept_peers: bool,
    pub peer_port: u16,
    /// Searches each loop may make per month through `loop_search`.
    pub search_budget: u32,
    /// Watches the changelogs of a loop's dependencies through `loop_search`.
    pub changelogs: bool,
    /// Threads whose chats others may read and write in, if they can also see the thread's
    /// worktree. Conversations are never shared otherwise.
    pub open_chats: BTreeSet<SessionId>,
    /// Paired machines whose people may start threads here, and write in open chats, without
    /// asking each time.
    pub welcome: BTreeSet<MachineId>,
    /// What the agents of threads started through Hyperlattice may do.
    pub freedoms: BTreeMap<SessionId, Freedom>,
    /// Pages shown in the desktop app's Environment tab, by thread.
    pub environments: BTreeMap<SessionId, String>,
    /// The page for T3 Code threads without one of their own.
    pub t3_code_url: String,
    /// Stops observing. Changes made while paused are never recorded.
    pub paused: bool,
    /// Added to the built-in deny list.
    pub deny: Vec<String>,
    /// Threads idle for longer than this are not watched.
    pub watch_hours: u32,
    pub sweep_seconds: u32,
    pub scan_seconds: u32,
    pub debounce_ms: u32,
    pub max_log_mb: u32,
    /// Worktrees that are not `off`.
    pub sharing: BTreeMap<WorktreeId, Sharing>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            machine_name: None,
            person: None,
            accept_peers: false,
            peer_port: 47_410,
            search_budget: 200,
            changelogs: false,
            open_chats: BTreeSet::new(),
            welcome: BTreeSet::new(),
            freedoms: BTreeMap::new(),
            environments: BTreeMap::new(),
            t3_code_url: "http://127.0.0.1:3773".into(),
            paused: false,
            deny: Vec::new(),
            watch_hours: 24,
            sweep_seconds: 30,
            scan_seconds: 15,
            debounce_ms: 120,
            max_log_mb: 512,
            sharing: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub const FILE_NAME: &'static str = "daemon.toml";

    pub fn load(config: &Path) -> Result<Self, String> {
        let path = config.join(Self::FILE_NAME);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        let settings: Self =
            toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
        settings.validate()?;
        Ok(settings)
    }

    pub fn validate(&self) -> Result<(), String> {
        for (name, value, least) in [
            ("watch_hours", self.watch_hours, 1),
            ("sweep_seconds", self.sweep_seconds, 1),
            ("scan_seconds", self.scan_seconds, 1),
            ("debounce_ms", self.debounce_ms, 10),
            ("max_log_mb", self.max_log_mb, 8),
        ] {
            if value < least {
                return Err(format!("{name} must be at least {least}"));
            }
        }
        self.deny_list().map(drop)
    }

    pub fn deny_list(&self) -> Result<DenyList, String> {
        DenyList::new(&self.deny).map_err(|error| format!("deny: {error}"))
    }

    pub fn save(&self, config: &Path) -> Result<(), String> {
        let write = || -> std::io::Result<()> {
            let text = toml::to_string(self).map_err(std::io::Error::other)?;
            std::fs::create_dir_all(config)?;
            let mut file = tempfile::NamedTempFile::new_in(config)?;
            file.write_all(text.as_bytes())?;
            file.persist(config.join(Self::FILE_NAME))?;
            Ok(())
        };
        write().map_err(|error| format!("cannot save {}: {error}", Self::FILE_NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_and_reject_mistakes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), Settings::default());
        let settings = Settings {
            paused: true,
            deny: vec!["internal/".into()],
            sharing: [(WorktreeId::from_u128(3), Sharing::Loop)].into(),
            ..Settings::default()
        };
        settings.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), settings);

        for text in ["pause = true", "deny = [\"a{\"]", "debounce_ms = 0"] {
            std::fs::write(dir.path().join(Settings::FILE_NAME), text).unwrap();
            assert!(Settings::load(dir.path()).is_err(), "{text}");
        }
    }
}

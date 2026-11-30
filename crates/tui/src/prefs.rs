use hl_core::{AccountId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub sidebar_open: bool,
    pub collapsed_projects: Vec<ProjectId>,
    pub sidebar_by_account: bool,
    pub last_session: Option<SessionId>,
    pub theme: Option<String>,
    pub default_account: Option<AccountId>,
    pub vim_mode: bool,
    #[serde(default = "default_true")]
    pub show_thinking: bool,
    pub verbose_transcript: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            sidebar_open: false,
            collapsed_projects: Vec::new(),
            sidebar_by_account: false,
            last_session: None,
            theme: None,
            default_account: None,
            vim_mode: false,
            show_thinking: true,
            verbose_transcript: false,
        }
    }
}

impl Prefs {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = toml::to_string(self).map_err(io::Error::other)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_survive_a_save_and_load() {
        let path = std::env::temp_dir().join(format!("hl-prefs-{}.toml", SessionId::random()));
        let prefs = Prefs {
            sidebar_open: false,
            collapsed_projects: vec![ProjectId::from_u128(7)],
            sidebar_by_account: true,
            last_session: Some(SessionId::from_u128(9)),
            theme: Some("light".into()),
            default_account: Some(AccountId::from_u128(3)),
            vim_mode: true,
            show_thinking: false,
            verbose_transcript: true,
        };
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path), prefs);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_missing_or_broken_file_gives_the_defaults() {
        let path = std::env::temp_dir().join(format!("hl-prefs-{}.toml", SessionId::random()));
        assert_eq!(Prefs::load(&path), Prefs::default());
        std::fs::write(&path, "sidebar_open = [").unwrap();
        assert_eq!(Prefs::load(&path), Prefs::default());
        std::fs::remove_file(&path).unwrap();
    }
}

use chrono::{DateTime, Utc};
use hl_core::{AccountId, ProjectId, SessionId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub prompt: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: Option<String>,
    pub permission: Option<String>,
    #[serde(default)]
    pub fast: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandUse {
    pub command: String,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionSnooze {
    Until { until: DateTime<Utc> },
    Indefinite,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub sidebar_open: bool,
    pub chat_open: bool,
    pub side_chat_width: Option<u16>,
    pub collapsed_projects: Vec<ProjectId>,
    pub pinned_sessions: Vec<SessionId>,
    pub sidebar_by_account: bool,
    pub sidebar_by_group: bool,
    pub sidebar_filter_history: Vec<String>,
    pub last_session: Option<SessionId>,
    pub theme: Option<String>,
    pub default_account: Option<AccountId>,
    pub vim_mode: bool,
    pub show_thinking: bool,
    pub verbose_transcript: bool,
    pub raw_output: bool,
    pub auto_verify: Vec<PathBuf>,
    pub scoped_models: Vec<String>,
    pub status_line: Option<Vec<String>>,
    pub presets: Vec<Preset>,
    pub save_prompt_history: bool,
    pub palette_recent: Vec<CommandUse>,
    pub templates: Vec<Template>,
    pub session_tags: BTreeMap<SessionId, Vec<String>>,
    pub session_notes: BTreeMap<SessionId, String>,
    pub session_groups: BTreeMap<SessionId, String>,
    #[serde(default, deserialize_with = "deserialize_snoozed_sessions")]
    pub snoozed_sessions: BTreeMap<SessionId, SessionSnooze>,
}

fn deserialize_snoozed_sessions<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<SessionId, SessionSnooze>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Valid(SessionSnooze),
        Invalid(serde::de::IgnoredAny),
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Table(BTreeMap<String, Entry>),
        Other(serde::de::IgnoredAny),
    }

    match Raw::deserialize(deserializer)? {
        Raw::Table(entries) => Ok(entries
            .into_iter()
            .filter_map(|(key, value)| match (key.parse::<SessionId>(), value) {
                (Ok(session), Entry::Valid(snooze)) => Some((session, snooze)),
                _ => None,
            })
            .collect()),
        Raw::Other(_) => Ok(BTreeMap::new()),
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            sidebar_open: false,
            chat_open: true,
            side_chat_width: None,
            collapsed_projects: Vec::new(),
            pinned_sessions: Vec::new(),
            sidebar_by_account: false,
            sidebar_by_group: false,
            sidebar_filter_history: Vec::new(),
            last_session: None,
            theme: None,
            default_account: None,
            vim_mode: false,
            show_thinking: true,
            verbose_transcript: false,
            raw_output: false,
            auto_verify: Vec::new(),
            scoped_models: Vec::new(),
            status_line: None,
            presets: Vec::new(),
            save_prompt_history: true,
            palette_recent: Vec::new(),
            templates: Vec::new(),
            session_tags: BTreeMap::new(),
            session_notes: BTreeMap::new(),
            session_groups: BTreeMap::new(),
            snoozed_sessions: BTreeMap::new(),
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
        let base_parent = path
            .parent()
            .ok_or_else(|| io::Error::other("Preference path has no parent"))?;
        let mut destination = path.to_path_buf();
        for _ in 0..40 {
            let Ok(target) = std::fs::read_link(&destination) else {
                break;
            };
            destination = if target.is_absolute() {
                target
            } else {
                destination.parent().unwrap_or(base_parent).join(target)
            };
        }
        let parent = destination
            .parent()
            .ok_or_else(|| io::Error::other("Preference path has no parent"))?;
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&destination).map_err(|error| error.error)?;
        #[cfg(unix)]
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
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
            chat_open: false,
            side_chat_width: Some(64),
            collapsed_projects: vec![ProjectId::from_u128(7)],
            pinned_sessions: vec![SessionId::from_u128(11)],
            sidebar_by_account: true,
            sidebar_by_group: false,
            sidebar_filter_history: vec!["pricing".into(), "deploy".into()],
            last_session: Some(SessionId::from_u128(9)),
            theme: Some("light".into()),
            default_account: Some(AccountId::from_u128(3)),
            vim_mode: true,
            show_thinking: false,
            verbose_transcript: true,
            raw_output: true,
            auto_verify: vec![PathBuf::from("/project")],
            scoped_models: vec!["codex-large".into(), "claude-large".into()],
            status_line: Some(vec!["model".into(), "effort".into(), "context".into()]),
            presets: vec![Preset {
                name: "Review".into(),
                prompt: Some("/review".into()),
                model: None,
                effort: Some("high".into()),
                mode: None,
                permission: None,
                fast: false,
            }],
            save_prompt_history: false,
            palette_recent: vec![CommandUse {
                command: "help.open".into(),
                count: 3,
            }],
            templates: vec![
                Template {
                    name: "review".into(),
                    text: "Review the diff for bugs.\n\n- Check \"quotes\" and 'apostrophes'\n"
                        .into(),
                },
                Template {
                    name: "plan".into(),
                    text: "Plan first, then implement.".into(),
                },
            ],
            session_tags: BTreeMap::from([(
                SessionId::from_u128(11),
                vec!["bug".into(), "urgent".into()],
            )]),
            session_notes: BTreeMap::from([(
                SessionId::from_u128(11),
                "investigate billing regression".into(),
            )]),
            session_groups: BTreeMap::from([(
                SessionId::from_u128(11),
                "Release validation".into(),
            )]),
            snoozed_sessions: BTreeMap::from([
                (
                    SessionId::from_u128(11),
                    SessionSnooze::Until {
                        until: DateTime::from_timestamp(1_900_000_000, 0).unwrap(),
                    },
                ),
                (SessionId::from_u128(12), SessionSnooze::Indefinite),
            ]),
        };
        prefs.save(&path).unwrap();
        assert_eq!(Prefs::load(&path), prefs);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn older_prefs_files_keep_saving_prompt_history() {
        let prefs: Prefs = toml::from_str("vim_mode = true").unwrap();
        assert!(prefs.vim_mode);
        assert!(prefs.save_prompt_history);
    }

    #[test]
    fn templates_serialize_as_named_tables_and_older_files_load_without_them() {
        let prefs = Prefs {
            templates: vec![Template {
                name: "fix".into(),
                text: "Fix the failing test.\nThen rerun it.".into(),
            }],
            ..Prefs::default()
        };
        let text = toml::to_string(&prefs).unwrap();
        assert!(text.contains("[[templates]]"), "{text}");
        assert_eq!(toml::from_str::<Prefs>(&text).unwrap(), prefs);
        let older: Prefs = toml::from_str("vim_mode = true").unwrap();
        assert!(older.vim_mode);
        assert!(older.templates.is_empty());
    }

    #[test]
    fn a_missing_or_broken_file_gives_the_defaults() {
        let path = std::env::temp_dir().join(format!("hl-prefs-{}.toml", SessionId::random()));
        assert_eq!(Prefs::load(&path), Prefs::default());
        std::fs::write(&path, "sidebar_open = [").unwrap();
        assert_eq!(Prefs::load(&path), Prefs::default());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn malformed_snooze_entries_are_dropped_without_losing_valid_prefs() {
        let valid_timed = SessionId::random();
        let valid_forever = SessionId::random();
        let bad_kind = SessionId::random();
        let bad_until = SessionId::random();
        let until = Utc::now() + chrono::Duration::hours(2);
        let text = format!(
            r#"
theme = "solarized"
vim_mode = true

[snoozed_sessions."{valid_timed}"]
kind = "until"
until = "{until_rfc}"

[snoozed_sessions."{valid_forever}"]
kind = "indefinite"

[snoozed_sessions."{bad_kind}"]
kind = "unknown_future_kind"

[snoozed_sessions."{bad_until}"]
kind = "until"
until = "not-a-timestamp"

[snoozed_sessions."not-a-session-id"]
kind = "indefinite"
"#,
            until_rfc = until.to_rfc3339(),
        );
        let path = std::env::temp_dir().join(format!("hl-prefs-{}.toml", SessionId::random()));
        std::fs::write(&path, text).unwrap();
        let loaded = Prefs::load(&path);
        std::fs::remove_file(&path).unwrap();

        assert_eq!(loaded.theme.as_deref(), Some("solarized"));
        assert!(loaded.vim_mode);
        assert_eq!(loaded.snoozed_sessions.len(), 2);
        assert_eq!(
            loaded.snoozed_sessions.get(&valid_timed),
            Some(&SessionSnooze::Until { until })
        );
        assert_eq!(
            loaded.snoozed_sessions.get(&valid_forever),
            Some(&SessionSnooze::Indefinite)
        );
        assert!(!loaded.snoozed_sessions.contains_key(&bad_kind));
        assert!(!loaded.snoozed_sessions.contains_key(&bad_until));
    }
}

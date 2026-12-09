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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPromptAttachment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_data: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPromptStash {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AccountId>,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<StoredPromptAttachment>,
    #[serde(default = "default_true")]
    pub expand_shortcuts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

fn default_true() -> bool {
    true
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
    pub stashed_prompts: Vec<StoredPromptStash>,
    pub session_tags: BTreeMap<SessionId, Vec<String>>,
    pub session_notes: BTreeMap<SessionId, String>,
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
            stashed_prompts: Vec::new(),
            session_tags: BTreeMap::new(),
            session_notes: BTreeMap::new(),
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
            stashed_prompts: vec![StoredPromptStash {
                account: Some(AccountId::from_u128(3)),
                text: "finish later".into(),
                attachments: vec![
                    StoredPromptAttachment {
                        file: Some(PathBuf::from("/tmp/notes.txt")),
                        ..StoredPromptAttachment::default()
                    },
                    StoredPromptAttachment {
                        image_mime: Some("image/png".into()),
                        image_data: Some("aGVsbG8=".into()),
                        ..StoredPromptAttachment::default()
                    },
                ],
                expand_shortcuts: false,
                original: Some("underlying draft".into()),
            }],
            session_tags: BTreeMap::from([(
                SessionId::from_u128(11),
                vec!["bug".into(), "urgent".into()],
            )]),
            session_notes: BTreeMap::from([(
                SessionId::from_u128(11),
                "investigate billing regression".into(),
            )]),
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
}

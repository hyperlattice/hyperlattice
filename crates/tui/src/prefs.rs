use crate::i18n::Language;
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkVisibility {
    #[default]
    ShowAll,
    HideSuccessful,
    HideAll,
    Zen,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SnoozeAttention {
    pub unread: bool,
    pub waiting: bool,
    pub failed: bool,
    pub transcript_loaded: bool,
    pub transcript_items: usize,
    pub errors: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
}

impl SnoozeAttention {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SnoozedSession {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "SnoozeAttention::is_empty")]
    pub attention: SnoozeAttention,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashedImage {
    pub mime: String,
    pub file: PathBuf,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptStashEntry {
    pub text: String,
    pub files: Vec<PathBuf>,
    pub images: Vec<StashedImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectTint {
    Gray,
    Red,
    Orange,
    Yellow,
    Green,
    Cyan,
    Blue,
    Violet,
}

impl ProjectTint {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "gray" | "grey" => Some(Self::Gray),
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" | "amber" => Some(Self::Yellow),
            "green" | "lime" | "emerald" => Some(Self::Green),
            "cyan" | "teal" | "sky" => Some(Self::Cyan),
            "blue" | "indigo" => Some(Self::Blue),
            "violet" | "purple" | "fuchsia" | "pink" | "rose" | "magenta" => Some(Self::Violet),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Gray => "gray",
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Cyan => "cyan",
            Self::Blue => "blue",
            Self::Violet => "violet",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectAppearance {
    pub icon: Option<String>,
    pub color: Option<ProjectTint>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub sidebar_open: bool,
    pub chat_open: bool,
    pub status_title: bool,
    pub side_chat_width: Option<u16>,
    pub terminal_rail_open: bool,
    pub terminal_tab_bar_bottom: bool,
    pub terminal_distinct_symbols: bool,
    pub collapsed_projects: Vec<ProjectId>,
    pub pinned_projects: Vec<ProjectId>,
    pub project_order: Vec<ProjectId>,
    pub session_order: Vec<SessionId>,
    pub session_groups: BTreeMap<String, Vec<SessionId>>,
    pub session_resume_ids: BTreeMap<SessionId, SessionId>,
    pub session_split_resume_ids: BTreeMap<SessionId, SessionId>,
    pub session_group_order: Vec<String>,
    pub collapsed_session_groups: Vec<String>,
    pub archived_projects: Vec<ProjectId>,
    pub project_appearances: BTreeMap<ProjectId, ProjectAppearance>,
    pub pinned_sessions: Vec<SessionId>,
    pub manual_unread_sessions: Vec<SessionId>,
    pub snoozed_sessions: BTreeMap<SessionId, SnoozedSession>,
    pub sidebar_by_account: bool,
    pub recent_chat_filters: Vec<String>,
    pub last_session: Option<SessionId>,
    pub theme: Option<String>,
    pub language: Language,
    pub default_account: Option<AccountId>,
    pub last_model: Option<String>,
    pub last_effort: Option<String>,
    pub last_fast: Option<bool>,
    pub vim_mode: bool,
    pub show_thinking: bool,
    pub verbose_transcript: bool,
    pub work_visibility: WorkVisibility,
    pub raw_output: bool,
    pub open_at_last_message: bool,
    pub usage_show_remaining: bool,
    pub auto_verify: Vec<PathBuf>,
    pub scoped_models: Vec<String>,
    pub status_line: Option<Vec<String>>,
    pub presets: Vec<Preset>,
    pub save_prompt_history: bool,
    pub palette_recent: Vec<CommandUse>,
    pub templates: Vec<Template>,
    pub prompt_stash: Vec<PromptStashEntry>,
    pub session_tags: BTreeMap<SessionId, Vec<String>>,
    pub session_notes: BTreeMap<SessionId, String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            sidebar_open: false,
            chat_open: true,
            status_title: false,
            side_chat_width: None,
            terminal_rail_open: true,
            terminal_tab_bar_bottom: false,
            terminal_distinct_symbols: false,
            collapsed_projects: Vec::new(),
            pinned_projects: Vec::new(),
            project_order: Vec::new(),
            session_order: Vec::new(),
            session_groups: BTreeMap::new(),
            session_resume_ids: BTreeMap::new(),
            session_split_resume_ids: BTreeMap::new(),
            session_group_order: Vec::new(),
            collapsed_session_groups: Vec::new(),
            archived_projects: Vec::new(),
            project_appearances: BTreeMap::new(),
            pinned_sessions: Vec::new(),
            manual_unread_sessions: Vec::new(),
            snoozed_sessions: BTreeMap::new(),
            sidebar_by_account: false,
            recent_chat_filters: Vec::new(),
            last_session: None,
            theme: None,
            language: Language::default(),
            default_account: None,
            last_model: None,
            last_effort: None,
            last_fast: None,
            vim_mode: false,
            show_thinking: true,
            verbose_transcript: false,
            work_visibility: WorkVisibility::ShowAll,
            raw_output: false,
            open_at_last_message: false,
            usage_show_remaining: false,
            auto_verify: Vec::new(),
            scoped_models: Vec::new(),
            status_line: None,
            presets: Vec::new(),
            save_prompt_history: true,
            palette_recent: Vec::new(),
            templates: Vec::new(),
            prompt_stash: Vec::new(),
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
            status_title: true,
            side_chat_width: Some(64),
            terminal_rail_open: true,
            terminal_tab_bar_bottom: true,
            terminal_distinct_symbols: true,
            collapsed_projects: vec![ProjectId::from_u128(7)],
            pinned_projects: vec![ProjectId::from_u128(8)],
            project_order: vec![ProjectId::from_u128(8), ProjectId::from_u128(7)],
            session_order: vec![SessionId::from_u128(11), SessionId::from_u128(10)],
            session_groups: BTreeMap::from([(
                "migration push".into(),
                vec![SessionId::from_u128(11), SessionId::from_u128(10)],
            )]),
            session_resume_ids: BTreeMap::from([(
                SessionId::from_u128(10),
                SessionId::from_u128(11),
            )]),
            session_split_resume_ids: BTreeMap::from([(
                SessionId::from_u128(12),
                SessionId::from_u128(13),
            )]),
            session_group_order: vec!["migration push".into()],
            collapsed_session_groups: vec!["migration push".into()],
            archived_projects: vec![ProjectId::from_u128(12)],
            project_appearances: BTreeMap::from([(
                ProjectId::from_u128(8),
                ProjectAppearance {
                    icon: Some("🚀".into()),
                    color: Some(ProjectTint::Cyan),
                },
            )]),
            pinned_sessions: vec![SessionId::from_u128(11)],
            manual_unread_sessions: vec![SessionId::from_u128(12)],
            snoozed_sessions: BTreeMap::from([
                (
                    SessionId::from_u128(11),
                    SnoozedSession {
                        until: Some(
                            DateTime::parse_from_rfc3339("2026-11-30T09:00:00Z")
                                .unwrap()
                                .with_timezone(&Utc),
                        ),
                        attention: SnoozeAttention {
                            unread: true,
                            waiting: true,
                            failed: false,
                            transcript_loaded: true,
                            transcript_items: 7,
                            errors: 1,
                            permission: Some("permission-1".into()),
                            question: None,
                            plan: None,
                        },
                    },
                ),
                (SessionId::from_u128(12), SnoozedSession::default()),
            ]),
            sidebar_by_account: true,
            recent_chat_filters: vec!["pricing".into(), "deploy".into()],
            last_session: Some(SessionId::from_u128(9)),
            theme: Some("light".into()),
            language: Language::Japanese,
            default_account: Some(AccountId::from_u128(3)),
            last_model: Some("claude-large".into()),
            last_effort: Some("high".into()),
            last_fast: Some(true),
            vim_mode: true,
            show_thinking: false,
            verbose_transcript: true,
            work_visibility: WorkVisibility::HideSuccessful,
            raw_output: true,
            open_at_last_message: true,
            usage_show_remaining: true,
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
            prompt_stash: vec![PromptStashEntry {
                text: "finish the migration".into(),
                files: vec![PathBuf::from("/tmp/schema.sql")],
                images: vec![StashedImage {
                    mime: "image/png".into(),
                    file: PathBuf::from("prompt-stash-images/abc.png"),
                    size_bytes: 3,
                }],
                original: None,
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
    #[test]
    fn prompt_stash_entries_default_missing_attachment_fields() {
        let entry: PromptStashEntry = toml::from_str(
            r#"
                text = "older format"
            "#,
        )
        .unwrap();
        assert_eq!(entry.text, "older format");
        assert!(entry.files.is_empty());
        assert!(entry.images.is_empty());
    }
}

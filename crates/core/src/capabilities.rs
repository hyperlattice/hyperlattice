use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    pub fork: bool,
    pub revert: bool,
    pub steer: bool,
    pub compact: bool,
    pub review: bool,
    pub goals: bool,
    pub images: bool,
    pub mentions: bool,
    pub subagents: bool,
    pub stop_subagents: bool,
    pub models: Vec<ModelInfo>,
    pub modes: Vec<ModeInfo>,
    pub permission_modes: Vec<ModeInfo>,
    pub efforts: Vec<String>,
    pub slash_commands: Vec<SlashCommand>,
    pub mcp_status: bool,
    pub in_app_login: bool,
    pub session_list: bool,
    #[serde(default)]
    pub prompt_suggestions: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub efforts: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeInfo {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    pub name: String,
    pub description: String,
}

pub mod accounts;
mod acp;
mod agent;
pub mod cloud;
mod codex_app;
pub mod context;
pub mod fake;
pub mod handoff;
pub mod history;
pub mod live;
pub mod orchestrator;
pub mod process;
pub mod remote;
pub mod spend;
pub mod worktree;

use hl_core::{EngineCommand, EngineEvent};
use tokio::sync::mpsc;

pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<EngineCommand>,
    pub events: mpsc::UnboundedReceiver<EngineEvent>,
}

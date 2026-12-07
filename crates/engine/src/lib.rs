pub mod accounts;
mod acp;
mod agent;
mod codex_app;
pub mod fake;
pub mod history;
pub mod live;
pub mod orchestrator;
pub mod process;
pub mod spend;

use hl_core::{EngineCommand, EngineEvent};
use tokio::sync::mpsc;

pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<EngineCommand>,
    pub events: mpsc::UnboundedReceiver<EngineEvent>,
}

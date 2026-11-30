pub mod accounts;
pub mod fake;
pub mod history;
pub mod live;

use hl_core::{EngineCommand, EngineEvent};
use tokio::sync::mpsc;

pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<EngineCommand>,
    pub events: mpsc::UnboundedReceiver<EngineEvent>,
}

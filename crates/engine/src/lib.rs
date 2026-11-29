pub mod fake;

use hl_core::{EngineCommand, EngineEvent};
use tokio::sync::mpsc;

pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<EngineCommand>,
    pub events: mpsc::UnboundedReceiver<EngineEvent>,
}

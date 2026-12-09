pub mod accounts;
mod acp;
mod agent;
mod codex_app;
pub mod fake;
pub mod history;
pub mod live;
pub mod process;
pub mod spend;
pub mod worktree;

use hl_core::{EngineCommand, EngineEvent};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<EngineCommand>,
    pub events: mpsc::UnboundedReceiver<EngineEvent>,
    /// Resolves once the engine has stopped and released its hook processes.
    pub stopped: Option<oneshot::Receiver<()>>,
}

/// How long callers wait for the engine to stop its hooks on shutdown.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(10);

impl EngineHandle {
    /// Asks the engine to stop and waits until it has terminated any running
    /// worktree hooks, so none outlive the process.
    pub async fn shutdown(&mut self) {
        let _ = self.commands.send(EngineCommand::Shutdown);
        if let Some(stopped) = self.stopped.take() {
            let _ = tokio::time::timeout(SHUTDOWN_WAIT, stopped).await;
        }
    }
}

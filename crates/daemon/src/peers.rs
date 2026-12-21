//! Paired machines: pairing, connecting, catching up, and answering about them.

use crate::protocol::{Call, Paired};
use crate::server::{Home, Shared};
use hl_core::{Machine, MachineId, Thread, Worktree};
use serde_json::Value;
use std::sync::Arc;

const MISSING: &str = "connecting to other machines is not built yet";

#[derive(Default)]
pub struct Peers {}

impl Peers {
    pub fn load(_home: &Home) -> Result<Self, String> {
        Ok(Self::default())
    }
}

/// Starts the listener for peers and a connection to each of them.
pub fn start(_shared: &Arc<Shared>) {}

/// Called when the members of the organization, or the way to reach them, changed.
pub fn members_changed(_shared: &Arc<Shared>) {}

/// The paired machine that owns this token.
pub fn authenticate(_shared: &Shared, _token: &str) -> Option<MachineId> {
    None
}

/// Accepts a machine that presents an invitation code.
pub fn pair(
    _shared: &Arc<Shared>,
    _code: &str,
    _machine: Machine,
    _token: String,
) -> Result<Paired, String> {
    Err(MISSING.into())
}

/// Threads on paired machines, as last seen.
pub fn threads(_shared: &Shared) -> Vec<Thread> {
    Vec::new()
}

pub fn worktrees(_shared: &Shared) -> Vec<Worktree> {
    Vec::new()
}

pub fn machines(_shared: &Shared) -> Vec<Machine> {
    Vec::new()
}

/// Answers `Invite`, `Join` and `Unpair`, and `Changes`, `Diff` and `File` for a peer.
pub async fn answer(_shared: &Arc<Shared>, _call: Call) -> Result<Value, String> {
    Err(MISSING.into())
}

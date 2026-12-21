//! Reaches peers through a hub when there is no direct route.

use crate::protocol::Call;
use crate::server::{Home, Shared};
use crate::wire::Wire;
use hl_core::{Machine, MachineId};
use serde_json::Value;
use std::sync::Arc;

#[derive(Default)]
pub struct Hub {}

impl Hub {
    pub fn load(_home: &Home) -> Result<Self, String> {
        Ok(Self::default())
    }
}

/// Connects to the hub this machine has joined, if any.
pub fn start(_shared: &Arc<Shared>) {}

/// The other machines in this one's organization, with whether each can be reached now.
pub fn members(_shared: &Shared) -> Vec<Machine> {
    Vec::new()
}

/// Opens an end-to-end encrypted connection to a member. The member serves it with
/// `Origin::Member`.
pub async fn dial(_shared: &Arc<Shared>, _member: MachineId) -> Result<Wire, String> {
    Err("hubs are not built yet".into())
}

/// Answers `Hub`, `JoinHub` and `LeaveHub`.
pub async fn answer(_shared: &Arc<Shared>, _call: Call) -> Result<Value, String> {
    Err("hubs are not built yet".into())
}

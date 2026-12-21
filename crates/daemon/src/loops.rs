//! Loop state, warnings, the approval queue, and the calls agents make.

use crate::protocol::Call;
use crate::server::{Home, Shared};
use hl_core::{LoopOp, MachineId};
use serde_json::Value;
use std::sync::Arc;

const MISSING: &str = "loops are not built yet";

#[derive(Default)]
pub struct Loops {}

impl Loops {
    pub fn load(_home: &Home) -> Result<Self, String> {
        Ok(Self::default())
    }
}

/// Starts keeping digests, footprints, presence and warnings up to date.
pub fn start(_shared: &Arc<Shared>) {}

/// Takes in operations from a paired machine.
pub async fn receive(_shared: &Arc<Shared>, _from: MachineId, _ops: Vec<LoopOp>) {}

/// This machine's own operations on the loops `peer` belongs to, for `LoopOps`.
pub fn own_ops(
    _store: &crate::store::Store,
    _shared: &Shared,
    _peer: MachineId,
) -> Result<Vec<LoopOp>, String> {
    Ok(Vec::new())
}

/// Whether both machines are members of a loop on this repository.
pub fn shares_repo(_shared: &Shared, _peer: MachineId, _repo: hl_core::RepoId) -> bool {
    false
}

/// Whether the peer is a member of the loop and may see its operations.
pub fn is_member(_shared: &Shared, _peer: MachineId, _loop_id: hl_core::LoopId) -> bool {
    false
}

/// Answers every loop call and `Agent`.
pub async fn answer(_shared: &Arc<Shared>, _call: Call) -> Result<Value, String> {
    Err(MISSING.into())
}

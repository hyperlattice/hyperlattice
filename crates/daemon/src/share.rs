//! Decides what a paired machine may see, and strips everything else.

use crate::protocol::Call;
use crate::server::Shared;
use crate::store::Store;
use hl_core::{Event, MachineId};
use serde_json::Value;

/// Answers a call from a paired machine with only what it may see.
pub fn answer(
    _store: &Store,
    _shared: &Shared,
    _peer: MachineId,
    _call: Call,
) -> Result<Value, String> {
    Err("this machine does not share anything yet".into())
}

/// The event as this peer may see it, or `None` if it may not.
pub fn outgoing(
    _store: &Store,
    _shared: &Shared,
    _peer: MachineId,
    _event: Event,
) -> Option<Event> {
    None
}

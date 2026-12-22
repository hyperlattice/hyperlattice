//! Lets machines that cannot reach each other talk through a server that cannot read what
//! they say. `docs/hub.md` explains the design and what the server can still learn.

pub mod client;
pub mod keys;
pub mod link;
mod message;
pub mod roster;
mod secure;
pub mod server;

pub use message::Refusal;

//! The per-machine daemon: finds agent threads, watches the worktrees they write to, and
//! streams attributed diffs.

mod apps;
pub mod attribution;
pub(crate) mod chat;
pub mod client;
mod clock;
mod core;
pub mod diff;
mod fork;
pub mod git;
mod hub;
pub mod launch;
mod links;
mod log;
mod loops;
pub mod observer;
mod panes;
mod peers;
pub mod policy;
pub mod programs;
pub mod protocol;
mod query;
mod route;
pub mod server;
pub mod settings;
mod share;
mod start;
pub mod store;
pub mod watcher;
pub mod wire;
mod workspace;

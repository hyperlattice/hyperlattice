//! The per-machine daemon: finds agent threads, watches the worktrees they write to, and
//! streams attributed diffs.

pub mod attribution;
pub mod client;
mod core;
pub mod diff;
pub mod git;
pub mod launch;
mod log;
pub mod observer;
pub mod policy;
pub mod protocol;
mod query;
pub mod server;
pub mod settings;
pub mod store;
pub mod watcher;

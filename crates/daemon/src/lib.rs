//! The per-machine daemon: finds agent threads, watches the worktrees they write to, and
//! streams attributed diffs.

#![allow(dead_code, reason = "features land one by one on top of shared types")]

pub mod attribution;
pub mod client;
mod core;
pub mod diff;
mod fork;
pub mod git;
mod hub;
pub mod launch;
mod log;
mod loops;
pub mod observer;
mod panes;
mod peers;
pub mod policy;
pub mod protocol;
mod query;
pub mod server;
pub mod settings;
mod share;
pub mod store;
pub mod watcher;
pub mod wire;

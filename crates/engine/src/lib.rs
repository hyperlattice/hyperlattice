//! Local agent-session observation: history readers, account usage, worktrees,
//! handoff packages, and the shared context store.

pub mod accounts;
pub mod context;
pub mod handoff;
pub mod history;
pub mod process;
pub mod spend;
pub mod worktree;

pub fn home_dir() -> Option<std::path::PathBuf> {
    dirs::home_dir()
}

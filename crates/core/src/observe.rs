//! What a daemon observes on its machine: threads, worktrees, and the changes between them.
//!
//! These types cross the daemon's local API, so their JSON form is the wire format.

use crate::ids::{MachineId, RepoId, SessionId, WorktreeId};
use crate::loops::LoopOp;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub id: MachineId,
    pub name: String,
    /// The person who uses it, if they gave a name.
    pub owner: Option<String>,
    pub online: bool,
    /// When its daemon was last heard from. `None` for this machine.
    pub last_seen: Option<DateTime<Utc>>,
    /// The agents that can be started on it.
    #[serde(default)]
    pub agents: Vec<Tool>,
}

/// One project, wherever it is cloned. Two clones share an id when their normalized remote
/// URLs match, or when neither has a remote and their first commits match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub id: RepoId,
    pub name: String,
    pub remote: Option<String>,
    /// Only read when there is no remote, because finding it walks the whole history.
    pub root_commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub id: WorktreeId,
    pub machine: MachineId,
    pub repo: Repo,
    /// `None` on another person's machine. Its folders are not shared.
    pub path: Option<PathBuf>,
    pub branch: Option<String>,
    pub head: Option<String>,
}

/// The program a person works in. T3 Code runs other vendors' agents, so this can differ
/// from the agent that wrote the session log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    T3Code,
    ClaudeCode,
    Codex,
    Cursor,
    Devin,
    Pi,
}

impl fmt::Display for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::T3Code => "T3 Code",
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::Devin => "Devin",
            Self::Pi => "Pi",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadState {
    Working,
    /// Waiting for a person to answer a question or allow something.
    Blocked,
    Idle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: SessionId,
    pub machine: MachineId,
    pub tool: Tool,
    /// The agent inside a `tool` that runs others. A T3 Code thread is a Claude Code or Codex
    /// session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Tool>,
    pub native_id: String,
    /// Child sessions still contribute edits, but do not appear as independent work.
    #[serde(default)]
    pub is_subagent: bool,
    pub title: String,
    pub state: ThreadState,
    /// Where the thread was started. `None` on another person's machine.
    pub cwd: Option<PathBuf>,
    /// The worktree the thread runs in, then any others it has written to.
    pub worktrees: Vec<WorktreeId>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Certainty {
    Likely,
    Certain,
}

/// Who wrote a change. This is inferred, so it always says how sure it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Author {
    Thread {
        thread: SessionId,
        certainty: Certainty,
    },
    Unknown,
}

impl Author {
    pub fn thread(&self) -> Option<SessionId> {
        match self {
            Self::Thread { thread, .. } => Some(*thread),
            Self::Unknown => None,
        }
    }

    pub fn certainty(&self) -> Option<Certainty> {
        match self {
            Self::Thread { certainty, .. } => Some(*certainty),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

/// A run of changed lines. Each line starts with ` `, `+`, or `-`, as in a unified diff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<String>,
}

/// Why a change has no text diff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opaque {
    Binary,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Hunks(Vec<Hunk>),
    Opaque(Opaque),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileChange {
    pub worktree: WorktreeId,
    /// Relative to the worktree, with forward slashes.
    pub path: String,
    pub kind: ChangeKind,
    pub body: Body,
    /// Content hashes on either side. `None` means the file did not exist.
    pub before: Option<String>,
    pub after: Option<String>,
    pub author: Author,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventBody {
    /// A thread appeared, or its title, state, or worktrees changed.
    Thread(Thread),
    /// A worktree appeared, or its branch or HEAD moved.
    Worktree(Worktree),
    Change(FileChange),
    /// Later evidence settled who wrote an earlier change.
    Attribution {
        change: u64,
        author: Author,
    },
    Loop {
        op: LoopOp,
    },
}

/// One entry in a machine's event log. Sequence numbers only grow and are never reused, so a
/// reader that knows the last one it saw can ask for everything after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    pub at: DateTime<Utc>,
    #[serde(flatten)]
    pub body: EventBody,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip_through_their_wire_format() {
        let event = Event {
            seq: 7,
            at: "2026-12-21T10:00:00Z".parse().unwrap(),
            body: EventBody::Change(FileChange {
                worktree: WorktreeId::from_u128(1),
                path: "src/a.rs".into(),
                kind: ChangeKind::Modified,
                body: Body::Hunks(vec![Hunk {
                    old_start: 1,
                    old_lines: 1,
                    new_start: 1,
                    new_lines: 1,
                    lines: vec!["-a".into(), "+b".into()],
                }]),
                before: Some("x".into()),
                after: Some("y".into()),
                author: Author::Thread {
                    thread: SessionId::from_u128(2),
                    certainty: Certainty::Certain,
                },
            }),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "change");
        assert_eq!(json["author"]["certainty"], "certain");
        assert_eq!(serde_json::from_value::<Event>(json).unwrap(), event);
    }
}

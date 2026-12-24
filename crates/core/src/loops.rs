//! A loop: the threads of several people and agents working on one repository.
//!
//! Loop state is a fold over `LoopOp`s. Each machine logs its own operations, and daemons
//! exchange them like any other event. No operation can invalidate another machine's: two
//! conflicting claims both stand, and both threads are warned.

use crate::ids::{ClaimId, LoopId, MachineId, PostId, RepoId, RequestId, SessionId, WorktreeId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// What a member may do. Each role includes the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Sees threads, changes, and the channel.
    Viewer,
    /// Also posts and claims files.
    Participant,
    /// Also edits the brief.
    Editor,
    /// Also adds and removes members.
    Admin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub machine: MachineId,
    /// The person, or the machine if they gave no name.
    pub name: String,
    pub role: Role,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Loop {
    pub id: LoopId,
    pub repo: RepoId,
    pub name: String,
    /// What the loop is for, written by a person.
    pub brief: String,
    pub members: Vec<Member>,
}

/// Files a thread intends to change. A claim warns others; it locks nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub id: ClaimId,
    pub thread: SessionId,
    pub machine: MachineId,
    pub globs: Vec<String>,
    pub note: String,
    pub expires_at: DateTime<Utc>,
}

/// What a thread is doing, built from its session log without a model call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    pub thread: SessionId,
    pub title: String,
    /// The latest thing a person asked for.
    pub goal: String,
    pub plan: Vec<String>,
    pub files: Vec<String>,
    /// Written by the agent itself, if it posted one.
    pub summary: Option<String>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub id: PostId,
    pub machine: MachineId,
    /// The agent thread that wrote it. `None` means a person did.
    pub thread: Option<SessionId>,
    pub text: String,
    /// Members named with `@`, or none for everyone.
    pub to: Vec<Mention>,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mention {
    Person(MachineId),
    Thread(SessionId),
}

/// The part of a file that one thread changed since the merge base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Footprint {
    pub thread: SessionId,
    pub worktree: WorktreeId,
    pub path: String,
    /// Line numbers of two footprints can only be compared if they share this commit.
    pub merge_base: Option<String>,
    /// First and last line replaced, counted in the merge base. Lines inserted between two
    /// others are the empty range `(n + 1, n)`.
    pub lines: Vec<(u32, u32)>,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Reading,
    Writing,
    /// From the thread's plan.
    Next,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presence {
    pub thread: SessionId,
    pub path: String,
    pub kind: ActivityKind,
    pub at: DateTime<Utc>,
}

/// One change to a loop, made on `machine`. `request` makes a retry count once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopOp {
    pub request: RequestId,
    pub loop_id: LoopId,
    pub machine: MachineId,
    pub at: DateTime<Utc>,
    pub action: LoopAction,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum LoopAction {
    /// The machine that creates a loop is its first admin.
    Create {
        repo: RepoId,
        name: String,
        brief: String,
    },
    Edit {
        name: Option<String>,
        brief: Option<String>,
    },
    SetMember {
        #[serde(flatten)]
        member: Member,
        /// As in `RemoveMember`, and only there if the role gets lower.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seen: Option<Vec<String>>,
    },
    RemoveMember {
        machine: MachineId,
        /// The changes this member made to the loop, as far as the remover knows them. Others
        /// do not count, or the member could still make some with an earlier date. The daemon
        /// fills this in.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seen: Option<Vec<String>>,
    },
    Claim(Claim),
    Release {
        claim: ClaimId,
    },
    Post(Post),
    Digest(Digest),
    /// Replaces the thread's earlier footprint of the same file. No lines removes it.
    Footprint(Footprint),
    Presence(Presence),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Shown to people only. Agents would drown in these.
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningKind {
    /// Two threads change overlapping lines.
    Lines,
    /// Two threads change the same file.
    File,
    /// A thread writes inside another thread's claim.
    Claim,
    /// A thread changes a file that another one read recently.
    Read,
}

impl WarningKind {
    pub fn severity(self) -> Severity {
        match self {
            Self::Lines => Severity::High,
            Self::File | Self::Claim => Severity::Medium,
            Self::Read => Severity::Low,
        }
    }
}

/// Two threads are about to collide. Derived on each machine, never sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// The same for the same threads, file, and kind, so that it is raised once.
    pub id: String,
    pub kind: WarningKind,
    pub severity: Severity,
    pub path: String,
    /// The thread that is changing the file.
    pub thread: SessionId,
    /// The thread it collides with.
    pub other: SessionId,
    pub claim: Option<ClaimId>,
    pub at: DateTime<Utc>,
}

//! The local API: JSON text messages over a WebSocket on the loopback interface.
//!
//! A client sends `Request`s and gets one `Message::Reply` or `Message::Error` for each.
//! The first must be `Hello`. After `Subscribe`, `Message::Event`s arrive in between.

use crate::settings::Settings;
use hl_core::{Author, Body, ChangeKind, Event, Machine, SessionId, WorktreeId};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

pub const VERSION: u32 = 1;

/// Written to a file only the current user can read. Knowing the token proves that a client
/// runs as that user; other users, and web pages, can also reach a loopback port.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Endpoint {
    pub address: SocketAddr,
    pub token: String,
    pub pid: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    #[serde(flatten)]
    pub call: Call,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Call {
    /// Replies with `Greeting`. The client decides whether it can use that version.
    Hello {
        token: String,
    },
    /// Replies with `Status`.
    Status,
    /// Replies with `Vec<Thread>`, most recently active first.
    Threads,
    /// Replies with `Vec<Worktree>`.
    Worktrees,
    /// Replies with `Vec<Event>`, all of them changes, with the best attribution known now.
    Changes(ChangeQuery),
    /// Replies with `Diff`.
    Diff {
        worktree: WorktreeId,
        base: Base,
    },
    /// The file a change produced. Replies with `Revision`.
    File {
        change: u64,
    },
    /// Replies with `Subscribed`, then sends events as they are logged.
    Subscribe {
        /// The last event already seen. Without it, only new events are sent.
        after: Option<Cursor>,
    },
    /// Replies with `Settings`.
    Settings,
    SaveSettings(Settings),
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Message {
    Reply {
        id: u64,
        result: serde_json::Value,
    },
    Error {
        id: u64,
        message: String,
    },
    Event(Event),
    /// Events after the subscriber's position were dropped to save space. The subscription
    /// continues from this position, and state built from earlier events must be reloaded.
    Reset(Cursor),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Greeting {
    pub protocol: u32,
}

/// A position in one machine's event log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub log: String,
    pub seq: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub machine: Machine,
    pub version: String,
    pub pid: u32,
    pub paused: bool,
    /// Files that are never recorded, whatever the settings say.
    pub built_in_deny: Vec<String>,
    pub cursor: Cursor,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Subscribed {
    pub cursor: Cursor,
    /// The requested position no longer exists, so state must be reloaded.
    pub reset: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ChangeQuery {
    /// Only changes in this thread's worktrees since it started, whoever made them.
    pub around: Option<SessionId>,
    pub after: u64,
    /// Newest first when set, oldest first otherwise.
    pub newest: bool,
    pub limit: usize,
    /// Leaves out the changed lines, for a client that only needs to know what happened.
    pub brief: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Base {
    Head,
    /// How the worktree was when the thread started, or when the daemon first saw it.
    Thread(SessionId),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diff {
    pub files: Vec<FileDiff>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FileDiff {
    pub path: String,
    pub kind: ChangeKind,
    pub body: Body,
    /// Everyone who wrote a part of it. Empty if it changed before it was watched.
    pub authors: Vec<Author>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Revision {
    /// `None` when the file did not exist, or when it has no text.
    pub before: Option<String>,
    pub after: Option<String>,
    pub authors: Vec<Author>,
    /// For each line of `after`, who wrote it, as an index into `authors`. `None` means the
    /// line is older than the log.
    pub lines: Vec<Option<u32>>,
}

//! What a machine and the hub say to each other.
//!
//! Each connection has one purpose. The hub sends a `Challenge`, the machine answers with a
//! signed `Hello` that names the purpose, and the rest depends on it. Messages between the
//! hub and a machine are JSON text. A stream between two machines is binary, and the hub
//! passes it on unread.

use crate::keys::{OrganizationId, SignKey, public, sign, verify};
use crate::roster::Entry;
use ed25519_dalek::SigningKey;
use futures_util::{Sink, SinkExt as _};
use hl_core::MachineId;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::time::Duration;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as Frame};
use uuid::Uuid;

pub const VERSION: u32 = 1;
/// The largest Noise message, which is also the largest message the hub accepts.
pub const MAX_FRAME: usize = 65_535;
/// How many entries of a member list travel in one message.
pub const BATCH: usize = 6;
/// The hub checks this often that the other side is still there.
pub const PING: Duration = Duration::from_secs(30);
/// Either side gives up on a connection that has been silent for this long.
pub const IDLE: Duration = Duration::from_secs(90);
/// How long sending one message may take before the other side counts as stuck.
pub const STALL: Duration = Duration::from_secs(120);

const HELLO: &[u8] = b"hyperlattice hello v1\0";

#[derive(Serialize, Deserialize)]
pub struct Introduction {
    pub organization: OrganizationId,
    /// A machine's key, or an invitation's for a machine that is joining.
    pub key: SignKey,
    pub purpose: Purpose,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    /// Starts an organization with its first entry.
    Create { token: Option<String>, entry: Entry },
    /// Adds an entry to the member list. The hub first sends what comes after `seen`.
    Write { seen: u64 },
    /// Keeps up with the member list, who is online, and calls from other machines.
    Stay { seen: u64 },
    /// Opens a stream to another machine.
    Dial { to: MachineId },
    /// Answers a call with the other end of its stream.
    Accept { call: Uuid },
}

/// An `Introduction`, signed together with the hub's nonce so that it works only once.
#[derive(Serialize, Deserialize)]
pub struct Hello {
    body: String,
    signature: String,
}

impl Hello {
    pub fn new(
        nonce: &str,
        organization: OrganizationId,
        key: &SigningKey,
        purpose: Purpose,
    ) -> Self {
        let introduction = Introduction {
            organization,
            key: public(key),
            purpose,
        };
        let body = text(&introduction);
        Self {
            signature: sign(key, HELLO, &signed(nonce, &body)),
            body,
        }
    }

    /// The introduction, if whoever sent it holds the key it names.
    pub fn open(&self, nonce: &str) -> Option<Introduction> {
        let introduction: Introduction = serde_json::from_str(&self.body).ok()?;
        verify(
            &introduction.key,
            HELLO,
            &signed(nonce, &self.body),
            &self.signature,
        )
        .then_some(introduction)
    }
}

fn signed(nonce: &str, body: &str) -> String {
    format!("{nonce}\n{body}")
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromHub {
    Challenge {
        version: u32,
        nonce: String,
    },
    /// The hub did what was asked, or is ready for the next step.
    Ready,
    Refused(Refusal),
    Entries {
        from: u64,
        entries: Vec<Entry>,
    },
    /// Every machine that is online now.
    Online(Vec<MachineId>),
    /// Another machine wants a stream.
    Call {
        id: Uuid,
        from: MachineId,
    },
}

/// Why the hub said no. It never sends text of its own, because nobody should have to trust it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    SetupToken,
    /// Not a member, or the invitation is not open.
    NotMember,
    /// Someone else changed the list first.
    Moved,
    /// The entry breaks a rule of the list.
    Invalid,
    /// This machine's clock is far from the hub's.
    Clock,
    /// The hub's list is shorter than the one this machine has.
    Behind,
    Offline,
    Busy,
    Full,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SetupToken => {
                "the setup token is wrong; whoever runs the hub finds it in the hub's data folder"
            }
            Self::NotMember => {
                "the hub does not know this machine or invitation; ask an admin for a new link"
            }
            Self::Moved => "other changes got in first; try again",
            Self::Invalid => "the hub did not accept the change",
            Self::Clock => "this machine's clock is wrong; set it and try again",
            Self::Behind => {
                "the hub has an older member list than this machine; it may have been restored \
                 from an old backup"
            }
            Self::Offline => "that machine is offline",
            Self::Busy => "the hub is busy; try again in a minute",
            Self::Full => "the hub or the organization is full",
        })
    }
}

pub fn text(message: &impl Serialize) -> String {
    // These types have string keys and no custom serializers, so this cannot fail.
    serde_json::to_string(message).unwrap_or_default()
}

/// Sends one frame, or reports a connection that is closed or stuck.
pub async fn send<S>(socket: &mut S, frame: Frame) -> Result<(), ()>
where
    S: Sink<Frame, Error = WsError> + Unpin,
{
    match tokio::time::timeout(STALL, socket.send(frame)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

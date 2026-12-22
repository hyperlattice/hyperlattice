//! A member's verified, persistent view of an organization.
use crate::keys::{Identity, NameKey, OrganizationId, decode, encode, public, random};
use crate::link::{Address, Link};
use crate::message::*;
use crate::roster::{Change, Entry, Grant, Invalid, Joiner, Ledger, Position, Roster};
pub use crate::secure::Stream;
use crate::secure::{Channel, Peer, Side, split_view};
use chrono::Utc;
use ed25519_dalek::SigningKey;
use futures_util::StreamExt as _;
use hl_core::{AccountId, MachineId, Role};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpStream, sync::watch, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message as Frame, protocol::WebSocketConfig},
};
use uuid::Uuid;
type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Result<T> = std::result::Result<T, Error>;
const WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Management {
    Create {
        address: Address,
        name: String,
        token: Option<String>,
    },
    Invite {
        grant: Grant,
    },
    Members,
    Role {
        person: String,
        role: Role,
    },
    Remove {
        person: String,
    },
    RemoveMachine {
        machine: MachineId,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Member {
    pub account: AccountId,
    pub person: String,
    pub role: Role,
    pub machine: MachineId,
    pub name: String,
    pub online: bool,
}

#[derive(Debug)]
pub enum Error {
    Closed,
    Handshake,
    Tampered,
    TooLong,
    SplitView,
    Refused(Refusal),
    Invalid(Invalid),
    Storage,
    Person,
    Protocol,
}
impl From<Invalid> for Error {
    fn from(e: Invalid) -> Self {
        Self::Invalid(e)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "could not connect to the hub or the connection closed",
            Self::Handshake => "could not authenticate the other machine",
            Self::Tampered => "invalid encrypted stream",
            Self::TooLong => "message too large",
            Self::SplitView => "conflicting organization histories",
            Self::Storage => "could not read or save hub membership",
            Self::Person => "use a unique person name or their full account ID",
            Self::Protocol => "unexpected hub response",
            Self::Refused(e) => return e.fmt(f),
            Self::Invalid(e) => return e.fmt(f),
        })
    }
}
impl std::error::Error for Error {}

async fn receive(socket: &mut Socket) -> Result<FromHub> {
    loop {
        match timeout(IDLE, socket.next()).await {
            Ok(Some(Ok(Frame::Text(data)))) => {
                return match serde_json::from_str(&data).map_err(|_| Error::Protocol)? {
                    FromHub::Refused(e) => Err(Error::Refused(e)),
                    msg => Ok(msg),
                };
            }
            Ok(Some(Ok(Frame::Ping(_) | Frame::Pong(_)))) => continue,
            _ => return Err(Error::Closed),
        }
    }
}
async fn connect(
    address: &Address,
    id: OrganizationId,
    key: &SigningKey,
    purpose: Purpose,
) -> Result<Socket> {
    if address.is_encrypted() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
    let config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_FRAME))
        .max_message_size(Some(MAX_FRAME));
    let (mut socket, _) =
        tokio_tungstenite::connect_async_with_config(address.to_string(), Some(config), true)
            .await
            .map_err(|_| Error::Closed)?;
    let FromHub::Challenge {
        version: VERSION,
        nonce,
    } = receive(&mut socket).await?
    else {
        return Err(Error::Protocol);
    };
    let hello = Hello::new(&nonce, id, key, purpose);
    send(&mut socket, Frame::text(text(&hello)))
        .await
        .map_err(|_| Error::Closed)?;
    Ok(socket)
}
async fn ready(socket: &mut Socket) -> Result<()> {
    match receive(socket).await? {
        FromHub::Ready => Ok(()),
        _ => Err(Error::Protocol),
    }
}
fn joiner(identity: &Identity, names: &NameKey, person: &str, machine: &str) -> Joiner {
    Joiner {
        keys: identity.keys(),
        person: names.seal(person),
        machine: names.seal(machine),
    }
}
#[derive(Serialize, Deserialize)]
struct Saved {
    address: Address,
    id: OrganizationId,
    names: String,
    entries: Vec<Entry>,
}
pub struct Client {
    pub address: Address,
    id: OrganizationId,
    names: NameKey,
    identity: Arc<Identity>,
    path: PathBuf,
    ledger: Mutex<Ledger>,
    changed: watch::Sender<()>,
    forgotten: std::sync::atomic::AtomicBool,
}
pub enum Event {
    Online(Vec<MachineId>),
    Call(MachineId, Uuid),
    Updated,
}
pub struct Presence(Socket);
impl Client {
    fn new(
        path: PathBuf,
        identity: Arc<Identity>,
        address: Address,
        names: NameKey,
        ledger: Ledger,
    ) -> Self {
        Self {
            path,
            identity,
            address,
            names,
            id: ledger.roster().id(),
            ledger: Mutex::new(ledger),
            changed: watch::channel(()).0,
            forgotten: false.into(),
        }
    }
    pub fn load(path: &Path, identity: Arc<Identity>) -> Result<Option<Self>> {
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::Storage),
        };
        let saved: Saved = serde_json::from_slice(&data).map_err(|_| Error::Storage)?;
        let ledger = Ledger::open(saved.id, saved.entries)?;
        let names = NameKey(decode(&saved.names).ok_or(Error::Storage)?);
        Ok(Some(Self::new(
            path.to_owned(),
            identity,
            saved.address,
            names,
            ledger,
        )))
    }
    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn save(&self, ledger: &Ledger) -> Result<()> {
        let data = Saved {
            address: self.address.clone(),
            id: self.id,
            names: encode(self.names.0.as_slice()),
            entries: ledger.entries().to_vec(),
        };
        let mut file = tempfile::NamedTempFile::new_in(self.path.parent().ok_or(Error::Storage)?)
            .map_err(|_| Error::Storage)?;
        serde_json::to_writer(&mut file, &data).map_err(|_| Error::Storage)?;
        file.as_file().sync_all().map_err(|_| Error::Storage)?;
        file.persist(&self.path).map_err(|_| Error::Storage)?;
        Ok(())
    }
    pub fn forget(&self) -> Result<()> {
        let _ledger = self.ledger();
        std::fs::remove_file(&self.path).map_err(|_| Error::Storage)?;
        self.forgotten
            .store(true, std::sync::atomic::Ordering::Release);
        self.changed.send_replace(());
        Ok(())
    }
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }
    fn merge(&self, from: u64, entries: Vec<Entry>) -> Result<()> {
        let mut ledger = self.ledger();
        if self.forgotten.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let old = ledger.roster().position();
        let result = ledger.merge(from, entries);
        if old != ledger.roster().position() {
            self.changed.send_replace(());
            self.save(&ledger)?;
        }
        Ok(result?)
    }
    pub fn name(&self) -> String {
        self.names.open(self.ledger().roster().name())
    }
    pub fn role(&self, machine: MachineId) -> Option<Role> {
        self.ledger().roster().find(machine).map(|(_, p, _)| p.role)
    }
    pub fn members(&self, online: &[MachineId]) -> Vec<Member> {
        let ledger = self.ledger();
        let mut members = Vec::new();
        for (&account, p) in ledger.roster().people() {
            for (&machine, m) in &p.machines {
                members.push(Member {
                    account,
                    person: self.names.open(&p.name),
                    role: p.role,
                    machine,
                    name: self.names.open(&m.name),
                    online: online.contains(&machine),
                });
            }
        }
        members
    }
    pub async fn create(
        path: PathBuf,
        identity: Arc<Identity>,
        address: Address,
        name: &str,
        token: Option<String>,
        person: &str,
        machine: &str,
    ) -> Result<Self> {
        let names = NameKey::generate();
        let entry = Roster::create(
            &identity,
            &names,
            name,
            joiner(&identity, &names, person, machine),
        );
        let id = OrganizationId(entry.hash().0);
        let ledger = Ledger::open(id, vec![entry.clone()])?;
        let mut socket = connect(
            &address,
            id,
            &identity.sign,
            Purpose::Create { entry, token },
        )
        .await?;
        ready(&mut socket).await?;
        let client = Self::new(path, identity, address, names, ledger);
        client.save(&client.ledger())?;
        Ok(client)
    }
    pub async fn join(
        path: PathBuf,
        identity: Arc<Identity>,
        link: Link,
        person: &str,
        machine: &str,
    ) -> Result<Self> {
        let Link {
            address,
            organization: id,
            invitation,
            names,
        } = link;
        let mut socket = connect(&address, id, &invitation, Purpose::Write { seen: 0 }).await?;
        let mut list = Vec::new();
        loop {
            match receive(&mut socket).await? {
                FromHub::Entries { from, entries }
                    if from == list.len() as u64
                        && !entries.is_empty()
                        && from + entries.len() as u64 <= crate::roster::MAX_ENTRIES =>
                {
                    list.extend(entries)
                }
                FromHub::Ready => break,
                _ => return Err(Error::Protocol),
            }
        }
        let ledger = Ledger::open(id, list)?;
        let entry = ledger.roster().draft_join(
            &identity,
            &invitation,
            joiner(&identity, &names, person, machine),
        );
        let client = Self::new(path, identity, address, names, ledger);
        client.submit(socket, entry).await?;
        Ok(client)
    }
    async fn submit(&self, mut socket: Socket, entry: Entry) -> Result<()> {
        let mut roster = self.ledger().roster().clone();
        let from = roster.position().len;
        roster.apply(&entry)?;
        send(&mut socket, Frame::text(text(&entry)))
            .await
            .map_err(|_| Error::Closed)?;
        ready(&mut socket).await?;
        self.merge(from, vec![entry])
    }
    pub async fn manage(&self, request: Management) -> Result<Option<Link>> {
        let seen = self.ledger().roster().position().len;
        let mut socket = connect(
            &self.address,
            self.id,
            &self.identity.sign,
            Purpose::Write { seen },
        )
        .await?;
        loop {
            match receive(&mut socket).await? {
                FromHub::Entries { from, entries } => self.merge(from, entries)?,
                FromHub::Ready => break,
                _ => return Err(Error::Protocol),
            }
        }
        let roster = self.ledger().roster().clone();
        let resolve = |name: &str| -> Result<AccountId> {
            let mut people = roster.people().iter().filter(|(id, p)| {
                id.to_string() == name || self.names.open(&p.name).eq_ignore_ascii_case(name)
            });
            let (&id, _) = people.next().ok_or(Error::Person)?;
            if people.next().is_some() {
                return Err(Error::Person);
            }
            Ok(id)
        };
        let mut link = None;
        let change = match request {
            Management::Invite { grant } => {
                let invitation = SigningKey::from_bytes(&random());
                let key = public(&invitation);
                link = Some(Link {
                    address: self.address.clone(),
                    organization: self.id,
                    invitation,
                    names: self.names.clone(),
                });
                Change::Invite {
                    invitation: key,
                    grant,
                    expires_at: Utc::now() + chrono::Duration::hours(24),
                }
            }
            Management::Role { person, role } => Change::SetRole {
                account: resolve(&person)?,
                role,
            },
            Management::Remove { person } => Change::Remove {
                account: resolve(&person)?,
            },
            Management::RemoveMachine { machine } => Change::RemoveMachine { machine },
            _ => return Err(Error::Protocol),
        };
        self.submit(socket, roster.draft(&self.identity, change))
            .await?;
        Ok(link)
    }
    pub async fn stay(&self) -> Result<Presence> {
        let seen = self.ledger().roster().position().len;
        connect(
            &self.address,
            self.id,
            &self.identity.sign,
            Purpose::Stay { seen },
        )
        .await
        .map(Presence)
    }
    pub async fn next(&self, presence: &mut Presence) -> Result<Event> {
        match receive(&mut presence.0).await? {
            FromHub::Entries { from, entries } => {
                self.merge(from, entries)?;
                Ok(Event::Updated)
            }
            FromHub::Online(ids) => Ok(Event::Online(ids)),
            FromHub::Call { id, from } => Ok(Event::Call(from, id)),
            _ => Err(Error::Protocol),
        }
    }
    pub async fn stream(
        self: &Arc<Self>,
        member: MachineId,
        call: Option<Uuid>,
        limit: usize,
    ) -> Result<Stream> {
        timeout(WAIT, self.open(member, call, limit))
            .await
            .map_err(|_| Error::Closed)?
    }
    async fn open(
        self: &Arc<Self>,
        member: MachineId,
        call: Option<Uuid>,
        limit: usize,
    ) -> Result<Stream> {
        let (purpose, side) = match call {
            Some(call) => (Purpose::Accept { call }, Side::Answering),
            None => (Purpose::Dial { to: member }, Side::Dialing),
        };
        let mut socket = connect(&self.address, self.id, &self.identity.sign, purpose).await?;
        ready(&mut socket).await?;
        let (peer, ours) = {
            let ledger = self.ledger();
            let roster = ledger.roster();
            let (_, _, m) = roster
                .find(member)
                .ok_or(Error::Refused(Refusal::NotMember))?;
            (
                Peer {
                    machine: member,
                    key: m.keys.noise,
                },
                roster.position(),
            )
        };
        let (mut channel, theirs) =
            Channel::open(socket, &self.identity, self.id, &peer, side, ours).await?;
        self.reconcile(&mut channel, ours, theirs).await?;
        let mut changed = self.subscribe();
        let client = Arc::downgrade(self);
        let local = self.identity.machine();
        let allowed = move |c: &Client| {
            let ledger = c.ledger();
            !c.forgotten.load(std::sync::atomic::Ordering::Acquire)
                && ledger.roster().has(local)
                && ledger.roster().has(member)
        };
        if !allowed(self) {
            return Err(Error::Refused(Refusal::NotMember));
        }
        Ok(channel.run(limit, async move {
            while changed.changed().await.is_ok() {
                if !client.upgrade().is_some_and(|c| allowed(&c)) {
                    break;
                }
            }
        }))
    }
    async fn reconcile(
        &self,
        channel: &mut Channel<MaybeTlsStream<TcpStream>>,
        ours: Position,
        theirs: Position,
    ) -> Result<()> {
        if theirs.len > crate::roster::MAX_ENTRIES {
            return Err(Error::SplitView);
        }
        if ours.len >= theirs.len {
            let (mut from, _) = self.ledger().after(theirs, 0).map_err(split_view)?;
            while from < ours.len {
                let end = (from + BATCH as u64).min(ours.len);
                let data = text(&self.ledger().entries()[from as usize..end as usize].to_vec());
                channel.send(&data).await?;
                from = end;
            }
        } else {
            let mut from = ours.len;
            while from < theirs.len {
                let data = channel.receive(MAX_FRAME).await?;
                let entries: Vec<Entry> =
                    serde_json::from_str(&data).map_err(|_| Error::SplitView)?;
                let end = from + entries.len() as u64;
                if end > theirs.len || end == from {
                    return Err(Error::SplitView);
                }
                self.merge(from, entries)?;
                from = end;
            }
            self.ledger().after(theirs, 0).map_err(split_view)?;
        }
        Ok(())
    }
}

//! Links this device with others, wherever they are. Nobody needs an account or a VPN.
//!
//! Every device has a key. iroh finds a device by the public half, connects directly when the
//! networks allow it and otherwise passes the encrypted traffic through a relay. An invitation
//! link holds that public key and a secret that works once. Afterwards both devices remember each
//! other's key, and a linked device's server gets an address on this machine's loopback interface,
//! where the interface uses it like any other server.
//!
//! Nothing here contacts the network until the first invitation is made or accepted.

use crate::log::note;
use crate::protocol::{
    Access, DeviceInvite, LinkedDevice, Links as View, Offer, Person, Sees, Share,
};
use crate::server::{Home, Shared, create_private_folder, json, write_private};
use crate::workspace::{self, Visitor, Workspace, free};
use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

pub(crate) mod pictures;
pub(crate) mod talk;

const PROTOCOL: &[u8] = b"hyperlattice/link/1";
const LINK: &str = "hyperlattice://join/";
const INVITE_HOURS: i64 = 24;
const MAX_MESSAGE: u16 = 32 * 1024;
const PATIENCE: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_secs(8);
/// Local addresses for linked devices start here.
const FIRST_PORT: u16 = 47430;
const CLOSED: u32 = 1;

/// Which of this machine's agents each guest may run. The server reads it for every request.
const SHARED_AI: &str = "shared-ai.json";
/// What each guest sees. The server reads it for every request.
const SHARING: &str = "sharing.json";
/// Before `SHARING`, all guests saw the same projects.
const SHARED_PROJECTS: &str = "shared-projects.json";
/// The server's limits for the IDs of agents.
const MAX_AI_ID: usize = 64;
const MAX_AI: usize = 64;

/// What guests' sessions may ask for at all. The server checks each request on top of this.
const GUEST_SCOPES: &[&str] = &["orchestration:read", "orchestration:operate"];

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Link {
    id: EndpointId,
    person: Person,
    name: String,
    /// What it may do here.
    gives: Access,
    /// What this device may do there.
    gets: Access,
    /// The agents here that it may run. Only guests have a list.
    #[serde(default)]
    ai: Vec<String>,
    /// What it sees here, by project. Only guests have it.
    #[serde(default)]
    shares: BTreeMap<String, Share>,
    /// Threads that stay hidden when their project, not shared now, is shared again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    hidden: BTreeMap<String, BTreeSet<String>>,
    /// Where its server answers on this machine.
    port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Invite {
    id: Uuid,
    /// Only a digest of the secret is kept.
    secret: String,
    access: Access,
    /// What the link starts with.
    #[serde(default)]
    ai: Vec<String>,
    #[serde(default)]
    shares: BTreeMap<String, Share>,
    expires_at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    key: SecretKey,
    /// The same on all of one person's devices.
    person: Uuid,
    #[serde(default)]
    links: Vec<Link>,
    #[serde(default)]
    invites: Vec<Invite>,
    /// The devices that may go by a person's ID. Everyone linked with someone learns their ID, so
    /// it proves nothing. It stays after a device is unlinked, as that person's messages do.
    #[serde(default)]
    known: BTreeMap<Uuid, BTreeSet<EndpointId>>,
}

impl Saved {
    /// Whose device this is. Another device can't join a person just by claiming their ID: it
    /// stays who it was, or becomes someone of its own.
    fn person_of(&mut self, device: EndpointId, claimed: Uuid) -> Uuid {
        let free = |id: &Uuid| {
            *id != self.person
                && self
                    .known
                    .get(id)
                    .is_none_or(|devices| devices.contains(&device))
        };
        let id = if free(&claimed) {
            claimed
        } else {
            self.links
                .iter()
                .filter(|link| link.id == device)
                .map(|link| link.person.id)
                .find(free)
                .unwrap_or_else(|| own_id(device))
        };
        self.known.entry(id).or_default().insert(device);
        id
    }
}

/// The ID of a person of whom only this device is known.
fn own_id(device: EndpointId) -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_OID, device.as_bytes())
}

/// How a device introduces itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Card {
    person: Person,
    name: String,
    /// Which picture they have. Missing if they never chose one, or their version knows of none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    picture: Option<pictures::Mark>,
}

/// The content of an invitation link.
#[derive(Serialize, Deserialize)]
struct Ticket {
    /// The device to dial.
    to: EndpointId,
    /// A relay it can be reached through, to find it sooner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    via: Option<RelayUrl>,
    secret: String,
    from: Card,
    access: Access,
}

/// The first message on every stream.
#[derive(Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
enum Ask {
    Join {
        secret: String,
        from: Card,
        gives: Access,
    },
    /// Keeps names and access up to date.
    Greet {
        from: Card,
        gives: Access,
    },
    /// Wants a code that signs in to the server here.
    SignIn,
    /// The rest of the stream is a connection to the server here.
    Server,
    Unlink,
    /// A message for the person here, or a copy for their other device.
    Tell(talk::Letter),
    /// Wants the picture that a card told of.
    Picture {
        hash: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
enum Answer {
    Card {
        from: Card,
        gives: Access,
    },
    Code {
        code: String,
    },
    /// In Base64.
    Picture {
        picture: String,
    },
    Done,
    /// The devices aren't linked, or not any more.
    Stranger,
    Refused {
        reason: String,
    },
}

pub(crate) struct Links {
    file: PathBuf,
    folder: PathBuf,
    saved: Mutex<Saved>,
    /// While sharing is paused, the server's files grant guests nothing.
    paused: AtomicBool,
    endpoint: tokio::sync::Mutex<Option<Endpoint>>,
    connections: Mutex<HashMap<EndpointId, Vec<Connection>>>,
    greeting: Mutex<HashSet<EndpointId>>,
    /// Links whose local address is being served.
    served: Mutex<HashSet<EndpointId>>,
    talks: talk::Talks,
    pictures: pictures::Pictures,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn digest(secret: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(secret))
}

/// Names come from other people, so they are cut to a sensible size.
fn short(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    let name = name.trim();
    if name.is_empty() { "Unnamed" } else { name }.to_owned()
}

fn tidy(mut card: Card) -> Card {
    card.name = short(&card.name);
    card.person.name = short(&card.person.name);
    card.picture = card.picture.filter(pictures::Mark::is_valid);
    card
}

/// A list of agents as a client sent it, checked and without repeats.
fn chosen(ai: Vec<String>) -> Result<Vec<String>, String> {
    let mut chosen: Vec<String> = Vec::new();
    for id in ai {
        let valid = id.len() <= MAX_AI_ID
            && id.starts_with(|c: char| c.is_ascii_alphabetic())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        if !valid {
            return Err("This is not the ID of an agent.".into());
        }
        if !chosen.contains(&id) {
            chosen.push(id);
        }
        if chosen.len() > MAX_AI {
            return Err("These are too many agents.".into());
        }
    }
    Ok(chosen)
}

/// The user's own devices may run every agent, and a device without access none.
fn kept<T: Default>(gives: Access, given: T) -> T {
    match gives {
        Access::Guest => given,
        Access::Owner | Access::None => T::default(),
    }
}

/// What a file for the server says about each guest. It knows a guest by the end of its `subject`.
fn by_guest<'a, T: Serialize>(links: &'a [Link], what: impl Fn(&'a Link) -> T) -> Vec<u8> {
    let guests: BTreeMap<_, _> = links
        .iter()
        .filter(|link| link.gives == Access::Guest)
        .map(|link| (link.id.to_string(), what(link)))
        .collect();
    serde_json::to_vec(&guests).unwrap_or_default()
}

/// A list of projects to share from now on.
pub(crate) fn from_now(projects: Vec<String>, past: bool) -> BTreeMap<String, Share> {
    let share = Share {
        since: Utc::now(),
        past,
        show: BTreeSet::new(),
        hide: BTreeSet::new(),
    };
    projects
        .into_iter()
        .map(|project| (project, share.clone()))
        .collect()
}

/// Remembers what was hidden in a project that is no longer shared.
fn stash(hidden: &mut BTreeMap<String, BTreeSet<String>>, project: &str, share: &Share) {
    if share.hide.is_empty() {
        hidden.remove(project);
    } else {
        hidden.insert(project.to_owned(), share.hide.clone());
    }
}

/// Turns an invitation into a link.
fn redeem(
    saved: &mut Saved,
    secret: &str,
    peer: EndpointId,
    from: Card,
    gives: Access,
    port: u16,
) -> Option<Link> {
    let found = saved
        .invites
        .iter()
        .position(|invite| invite.secret == secret)?;
    let invite = saved.invites.remove(found);
    let mut person = from.person;
    person.id = if invite.access == Access::Owner {
        // The joining device becomes this person's, but it sent its card before that.
        saved.person
    } else {
        saved.person_of(peer, person.id)
    };
    let mut shares = invite.shares;
    for share in shares.values_mut() {
        // “New threads” are new to whoever joins, not to whoever made the invitation.
        share.since = Utc::now();
    }
    let mut hidden = BTreeMap::new();
    if let Some(before) = saved.links.iter().find(|link| link.id == peer) {
        hidden.clone_from(&before.hidden);
        for (project, share) in &before.shares {
            stash(&mut hidden, project, share);
        }
    }
    for (project, share) in &mut shares {
        share
            .hide
            .extend(hidden.remove(project).unwrap_or_default());
    }
    let link = Link {
        id: peer,
        person,
        name: from.name,
        gives: invite.access,
        gets: gives,
        ai: kept(invite.access, invite.ai),
        shares: kept(invite.access, shares),
        hidden: kept(invite.access, hidden),
        port,
    };
    saved.links.retain(|link| link.id != peer);
    saved.links.push(link.clone());
    Some(link)
}

fn subject(link: &Link) -> String {
    let kind = match link.gives {
        Access::Owner => "device",
        Access::Guest | Access::None => "guest",
    };
    format!("hyperlattice-{kind}:{}", link.id)
}

impl Links {
    pub fn load(home: &Home, paused: bool) -> Result<Self, String> {
        let file = home.folder().join("links.json");
        let mut saved = match std::fs::read(&file) {
            Ok(text) => serde_json::from_slice(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved {
                key: SecretKey::generate(),
                person: Uuid::new_v4(),
                links: Vec::new(),
                invites: Vec::new(),
                known: BTreeMap::new(),
            },
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        // Devices that were grouped before their IDs were checked stay so.
        for link in &saved.links {
            if link.person.id != saved.person {
                let devices = saved.known.entry(link.person.id).or_default();
                devices.insert(link.id);
            }
        }
        let folder = workspace::folder(home);
        let old = folder.join(SHARED_PROJECTS);
        if let Some(projects) = std::fs::read(&old)
            .ok()
            .and_then(|text| serde_json::from_slice::<Vec<String>>(&text).ok())
        {
            for link in &mut saved.links {
                link.shares = kept(link.gives, from_now(projects.clone(), false));
            }
        }
        let links = Self {
            file,
            folder,
            saved: Mutex::new(saved),
            paused: AtomicBool::new(paused),
            endpoint: tokio::sync::Mutex::default(),
            connections: Mutex::default(),
            served: Mutex::default(),
            greeting: Mutex::default(),
            talks: talk::Talks::load(home)?,
            pictures: pictures::Pictures::load(home),
        };
        links.drop_pictures();
        // The file may be older than the links, so nobody may come in before it is right.
        if old.exists() {
            links.change(|_| ())?;
            std::fs::remove_file(&old).map_err(|error| format!("{}: {error}", old.display()))?;
        }
        links.write_rights(&links.links())?;
        Ok(links)
    }

    /// Tells the server what guests may do.
    fn write_rights(&self, links: &[Link]) -> Result<(), String> {
        let links = if self.paused.load(Ordering::SeqCst) {
            &[]
        } else {
            links
        };
        create_private_folder(&self.folder)
            .map_err(|error| format!("{}: {error}", self.folder.display()))?;
        for (name, text) in [
            (SHARED_AI, by_guest(links, |link| &link.ai)),
            (SHARING, by_guest(links, |link| &link.shares)),
        ] {
            let file = self.folder.join(name);
            write_private(&file, &text).map_err(|error| format!("{}: {error}", file.display()))?;
        }
        Ok(())
    }

    /// Goes back to what was. Without the files, guests may do nothing.
    fn restore_rights(&self, links: &[Link]) {
        if self.write_rights(links).is_err() {
            for name in [SHARED_AI, SHARING] {
                let _ = std::fs::remove_file(self.folder.join(name));
            }
        }
    }

    /// Pauses or resumes what guests may do. The server also cancels and stops their work.
    pub fn pause(&self, paused: bool) -> Result<(), String> {
        // Holding on to the links keeps a change to them from writing the files in between.
        let saved = lock(&self.saved);
        self.paused.store(paused, Ordering::SeqCst);
        let written = self.write_rights(&saved.links);
        if written.is_err() {
            for name in [SHARED_AI, SHARING] {
                let _ = std::fs::remove_file(self.folder.join(name));
            }
        }
        written
    }

    /// Changes what is remembered. Nothing changes if it can't be written down.
    fn change<T>(&self, change: impl FnOnce(&mut Saved) -> T) -> Result<T, String> {
        let mut saved = lock(&self.saved);
        let before = (
            saved.person,
            saved.links.clone(),
            saved.invites.clone(),
            saved.known.clone(),
        );
        let now = Utc::now();
        saved.invites.retain(|invite| invite.expires_at > now);
        let result = change(&mut saved);
        let text = serde_json::to_vec_pretty(&*saved).unwrap_or_default();
        // This comes first, so a link is never in use without its restriction.
        if let Err(error) = self.write_rights(&saved.links) {
            (saved.person, saved.links, saved.invites, saved.known) = before;
            self.restore_rights(&saved.links);
            return Err(error);
        }
        let written = self
            .file
            .parent()
            .map_or(Ok(()), create_private_folder)
            .and_then(|()| write_private(&self.file, &text));
        if let Err(error) = written {
            (saved.person, saved.links, saved.invites, saved.known) = before;
            self.restore_rights(&saved.links);
            return Err(format!("{}: {error}", self.file.display()));
        }
        Ok(result)
    }

    fn link(&self, id: EndpointId) -> Option<Link> {
        lock(&self.saved)
            .links
            .iter()
            .find(|link| link.id == id)
            .cloned()
    }

    fn links(&self) -> Vec<Link> {
        lock(&self.saved).links.clone()
    }

    fn expects_someone(&self) -> bool {
        let saved = lock(&self.saved);
        let now = Utc::now();
        !saved.links.is_empty() || saved.invites.iter().any(|invite| invite.expires_at > now)
    }

    // A dial can outlast several maintenance ticks. Only suppress duplicate
    // background greetings, never a user's invitation or sign-in attempt.
    fn begin_greeting(&self, id: EndpointId) -> bool {
        lock(&self.greeting).insert(id)
    }

    /// Ends a greeting, unless this user's picture is another one than it told of.
    fn end_greeting(&self, id: EndpointId, told: Option<&pictures::Mark>) -> bool {
        // Whoever changes it after this finds the greeting gone, and starts another.
        let mut greeting = lock(&self.greeting);
        let done = self.pictures.yours().as_ref() == told;
        if done {
            greeting.remove(&id);
        }
        done
    }

    fn live(&self, id: EndpointId) -> Option<Connection> {
        let mut connections = lock(&self.connections);
        let list = connections.get_mut(&id)?;
        list.retain(|connection| connection.close_reason().is_none());
        list.last().cloned()
    }

    fn remember(&self, connection: &Connection) {
        lock(&self.connections)
            .entry(connection.remote_id())
            .or_default()
            .push(connection.clone());
    }

    fn hang_up(&self, id: EndpointId) {
        for connection in lock(&self.connections).remove(&id).unwrap_or_default() {
            connection.close(CLOSED.into(), b"");
        }
    }

    /// Ends what guests have open. They return at once and get what they may see now.
    pub fn refresh_guests(&self) {
        for link in self.links() {
            if link.gives == Access::Guest {
                self.hang_up(link.id);
            }
        }
    }

    /// Replaces the agents here that these devices may run.
    pub fn share_ai(&self, devices: &[String], ai: Vec<String>) -> Result<(), String> {
        let ai = chosen(ai)?;
        self.allow(devices, |link| link.ai.clone_from(&ai))
    }

    pub fn share_project(
        &self,
        devices: &[String],
        project: &str,
        sees: Sees,
    ) -> Result<(), String> {
        let new = Share {
            since: Utc::now(),
            past: sees == Sees::All,
            show: BTreeSet::new(),
            hide: BTreeSet::new(),
        };
        self.allow(devices, |link| match link.shares.get_mut(project) {
            _ if sees == Sees::Nothing => {
                if let Some(share) = link.shares.remove(project) {
                    stash(&mut link.hidden, project, &share);
                }
            }
            Some(share) => share.past = sees == Sees::All,
            None => {
                let mut share = new.clone();
                share.hide = link.hidden.remove(project).unwrap_or_default();
                link.shares.insert(project.to_owned(), share);
            }
        })
    }

    pub fn share_thread(
        &self,
        devices: &[String],
        project: &str,
        thread: &str,
        on: bool,
    ) -> Result<(), String> {
        self.allow(devices, |link| {
            if let Some(share) = link.shares.get_mut(project) {
                let (to, from) = if on {
                    (&mut share.show, &mut share.hide)
                } else {
                    (&mut share.hide, &mut share.show)
                };
                from.remove(thread);
                to.insert(thread.to_owned());
            }
        })
    }

    /// Changes what these guests may do here, for all of them or none.
    fn allow(&self, devices: &[String], change: impl Fn(&mut Link)) -> Result<(), String> {
        let gone = || "This device isn't linked any more.".to_owned();
        let ids = devices
            .iter()
            .map(|device| device.parse().map_err(|_| gone()))
            .collect::<Result<HashSet<EndpointId>, _>>()?;
        let mut changed = Vec::new();
        // A device may be unlinked at the same time, so this looks while nothing else can change.
        self.change(|saved| {
            let linked = |id: &EndpointId| saved.links.iter().any(|link| link.id == *id);
            if !ids.iter().all(linked) {
                return Err(gone());
            }
            for link in &mut saved.links {
                if link.gives != Access::Guest || !ids.contains(&link.id) {
                    continue;
                }
                let before = (link.ai.clone(), link.shares.clone());
                change(link);
                if before != (link.ai.clone(), link.shares.clone()) {
                    changed.push(link.id);
                }
            }
            Ok(())
        })??;
        // Their next connection starts with what they may do now.
        for id in changed {
            self.hang_up(id);
        }
        Ok(())
    }

    pub fn refresh_all(&self) {
        for link in self.links() {
            self.hang_up(link.id);
        }
    }

    pub async fn close(&self) {
        if let Some(endpoint) = self.endpoint.lock().await.take() {
            endpoint.close().await;
        }
    }
}

fn card(shared: &Shared) -> Card {
    let machine = shared.machine();
    // Release the saved-links lock before reading pictures. Incoming pictures lock in reverse.
    let id = lock(&shared.links.saved).person;
    Card {
        person: Person {
            id,
            name: machine.owner.unwrap_or_else(|| machine.name.clone()),
        },
        name: machine.name,
        picture: shared.links.pictures.yours(),
    }
}

/// Comes back to devices that were linked before.
pub(crate) fn start(shared: &Arc<Shared>) {
    let shared = shared.clone();
    tokio::spawn(async move {
        loop {
            if shared.links.expects_someone() {
                match endpoint(&shared).await {
                    Ok(_) => {
                        for link in shared.links.links() {
                            if link.gets != Access::None {
                                serve(&shared, &link);
                            }
                            if shared.links.live(link.id).is_none() {
                                greet(&shared, link.id, true);
                            } else {
                                pictures::fetch(&shared, link.id);
                                let shared = shared.clone();
                                tokio::spawn(async move { talk::deliver(&shared, link.id).await });
                            }
                        }
                    }
                    Err(error) => note(error),
                }
            } else {
                shared.links.close().await;
            }
            tokio::time::sleep(RETRY).await;
        }
    });
}

async fn endpoint(shared: &Arc<Shared>) -> Result<Endpoint, String> {
    let mut current = shared.links.endpoint.lock().await;
    if let Some(endpoint) = current.as_ref() {
        return Ok(endpoint.clone());
    }
    let key = lock(&shared.links.saved).key.clone();
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(key)
        .alpns(vec![PROTOCOL.to_vec()])
        .bind()
        .await
        .map_err(|error| format!("This device could not go online: {error}"))?;
    *current = Some(endpoint.clone());
    let (listener, shared) = (endpoint.clone(), shared.clone());
    tokio::spawn(async move {
        while let Some(incoming) = listener.accept().await {
            let shared = shared.clone();
            tokio::spawn(async move {
                if let Ok(Ok(connection)) = tokio::time::timeout(PATIENCE, incoming).await {
                    attend(shared, connection).await;
                }
            });
        }
    });
    Ok(endpoint)
}

async fn dial(shared: &Arc<Shared>, to: EndpointAddr) -> Result<Connection, String> {
    let id = to.id;
    if let Some(connection) = shared.links.live(id) {
        return Ok(connection);
    }
    let endpoint = endpoint(shared).await?;
    let connection = tokio::time::timeout(PATIENCE, endpoint.connect(to, PROTOCOL))
        .await
        .map_err(|_| "That device can't be reached now.".to_owned())?
        .map_err(|_| "That device can't be reached now.".to_owned())?;
    tokio::spawn(attend(shared.clone(), connection.clone()));
    Ok(connection)
}

/// Answers the other end until the connection closes. Both ends may ask.
async fn attend(shared: Arc<Shared>, connection: Connection) {
    let peer = connection.remote_id();
    if shared.links.link(peer).is_some() {
        shared.links.remember(&connection);
    }
    while let Ok((send, receive)) = connection.accept_bi().await {
        let known = shared.links.link(peer).is_some();
        let work = answer_stream(shared.clone(), connection.clone(), send, receive);
        if known {
            tokio::spawn(work);
        } else {
            // A stranger gets one try with an invitation.
            work.await;
            if shared.links.link(peer).is_none() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                connection.close(CLOSED.into(), b"");
                return;
            }
        }
    }
}

async fn answer_stream(
    shared: Arc<Shared>,
    connection: Connection,
    mut send: SendStream,
    mut receive: RecvStream,
) {
    let Ok(Ok(ask)) = tokio::time::timeout(PATIENCE, hear::<Ask>(&mut receive)).await else {
        return;
    };
    let peer = connection.remote_id();
    let answer = match ask {
        Ask::Server => {
            // Refusing means closing the stream, like a server that isn't there.
            if let Err(error) = lend(&shared, peer, send, receive).await {
                note(format!("a linked device was not served: {error}"));
            }
            return;
        }
        Ask::Join {
            secret,
            from,
            gives,
        } => join(&shared, &connection, &secret, tidy(from), gives),
        Ask::Greet { from, gives } => update(&shared, peer, tidy(from), gives),
        Ask::SignIn => sign_in_here(&shared, peer).await,
        Ask::Tell(letter) => talk::receive(&shared, peer, &letter),
        Ask::Picture { hash } => Ok(shared.links.lend_picture(peer, &hash)),
        Ask::Unlink => forget(&shared, peer).await.map(|()| Answer::Done),
    };
    let answer = answer.unwrap_or_else(|reason| Answer::Refused { reason });
    let _ = say(&mut send, &answer).await;
    let _ = send.finish();
    let _ = tokio::time::timeout(PATIENCE, send.stopped()).await;
}

/// Accepts a device that has an invitation from here.
fn join(
    shared: &Arc<Shared>,
    connection: &Connection,
    secret: &str,
    from: Card,
    gives: Access,
) -> Result<Answer, String> {
    let peer = connection.remote_id();
    let secret = digest(secret);
    let before = shared.links.link(peer);
    let port = port_for(shared, before.as_ref())?;
    let picture = from.picture.clone();
    let link = shared
        .links
        .change(|saved| redeem(saved, &secret, peer, from, gives, port))?;
    let link = link.ok_or("This invitation was used or has expired. Ask for a new one.")?;
    note(format!("linked with {} ({peer})", link.name));
    copy_talks(shared, before.as_ref(), &link);
    shared.links.drop_pictures();
    let later = shared.clone();
    let person = link.person.id;
    tokio::spawn(async move {
        // It must know of the link before it is asked for anything.
        tokio::time::sleep(Duration::from_secs(2)).await;
        pictures::hear(&later, peer, person, picture);
    });
    if before.is_none() {
        shared.links.remember(connection);
    }
    retire(shared, before, &link);
    if link.gets != Access::None {
        serve(shared, &link);
    }
    Ok(Answer::Card {
        from: card(shared),
        gives: link.gives,
    })
}

/// Takes over what a linked device says about itself. Replies with whose it is.
fn introduce(saved: &mut Saved, peer: EndpointId, from: Card, gives: Access) -> Option<Person> {
    let found = saved.links.iter().position(|link| link.id == peer)?;
    let mut person = from.person;
    if saved.links[found].gives != Access::Owner {
        person.id = saved.person_of(peer, person.id);
    }
    let link = &mut saved.links[found];
    link.person = person.clone();
    link.name = from.name;
    link.gets = gives;
    Some(person)
}

fn update(
    shared: &Arc<Shared>,
    peer: EndpointId,
    from: Card,
    gives: Access,
) -> Result<Answer, String> {
    let Some(link) = shared.links.link(peer) else {
        return Ok(Answer::Stranger);
    };
    let picture = from.picture.clone();
    let mut owner = link.person.id;
    if link.name != from.name
        || link.gets != gives
        || link.person.id != from.person.id
        || link.person.name != from.person.name
    {
        let Some(person) = shared
            .links
            .change(|saved| introduce(saved, peer, from, gives))?
        else {
            return Ok(Answer::Stranger);
        };
        owner = person.id;
        if link.gets == Access::None && gives != Access::None {
            serve(shared, &link);
        }
        let before = link.person.id;
        let links = shared.links.links();
        if before != person.id && !links.iter().any(|link| link.person.id == before) {
            shared.links.talks.rename(before, &person)?;
            shared.links.drop_pictures();
        }
    }
    pictures::hear(shared, peer, owner, picture);
    Ok(Answer::Card {
        from: card(shared),
        gives: link.gives,
    })
}

/// The link of a device that may use the server here now.
fn admitted(shared: &Shared, peer: EndpointId) -> Result<Link, String> {
    let link = shared
        .links
        .link(peer)
        .filter(|link| link.gives != Access::None)
        .ok_or("This device isn't shared with you.")?;
    if link.gives == Access::Guest && shared.settings().paused {
        return Err("Sharing is paused there.".into());
    }
    Ok(link)
}

async fn sign_in_here(shared: &Shared, peer: EndpointId) -> Result<Answer, String> {
    let link = admitted(shared, peer)?;
    let visitor = Visitor {
        label: &format!("{} · {}", link.person.name, link.name),
        subject: &subject(&link),
        scopes: match link.gives {
            Access::Owner => &[],
            Access::Guest | Access::None => GUEST_SCOPES,
        },
    };
    // The server must run, or its database could be too old for the code.
    shared.workspace.port().await?;
    let code = shared.workspace.admit(visitor).await?;
    Ok(Answer::Code { code })
}

/// Connects a stream from another device to the server here.
async fn lend(
    shared: &Shared,
    peer: EndpointId,
    send: SendStream,
    receive: RecvStream,
) -> Result<(), String> {
    admitted(shared, peer)?;
    let port = shared.workspace.port().await?;
    let mut server = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|error| error.to_string())?;
    let _ = server.set_nodelay(true);
    let mut stream = tokio::io::join(receive, send);
    let _ = tokio::io::copy_bidirectional(&mut server, &mut stream).await;
    Ok(())
}

/// Gives a linked device's server an address on this machine.
fn serve(shared: &Arc<Shared>, link: &Link) {
    if !lock(&shared.links.served).insert(link.id) {
        return;
    }
    let (shared, id, port) = (shared.clone(), link.id, link.port);
    tokio::spawn(async move {
        match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => {
                // Browsers may look for `localhost` here first.
                let second = TcpListener::bind(("::1", port)).await.ok();
                let accept = async || match &second {
                    Some(second) => tokio::select! {
                        next = listener.accept() => next,
                        next = second.accept() => next,
                    },
                    None => listener.accept().await,
                };
                while shared.links.link(id).is_some_and(|link| link.port == port) {
                    // Wakes up now and then to see whether the link is still there.
                    let next = tokio::time::timeout(RETRY, accept()).await;
                    let Ok(Ok((stream, _))) = next else { continue };
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        // The interface shows that the device is away when this closes.
                        let _ = borrow(&shared, id, stream).await;
                    });
                }
            }
            Err(error) => note(format!("cannot listen on port {port}: {error}")),
        }
        lock(&shared.links.served).remove(&id);
    });
}

async fn borrow(shared: &Arc<Shared>, id: EndpointId, mut stream: TcpStream) -> Result<(), String> {
    let _ = stream.set_nodelay(true);
    let connection = dial(shared, id.into()).await?;
    let (mut send, receive) = connection
        .open_bi()
        .await
        .map_err(|error| error.to_string())?;
    say(&mut send, &Ask::Server).await?;
    let mut remote = tokio::io::join(receive, send);
    let _ = tokio::io::copy_bidirectional(&mut stream, &mut remote).await;
    Ok(())
}

/// Tells a device who this is now. One greeting at a time is enough: it goes on for as long as this
/// user's picture changes meanwhile.
fn greet(shared: &Arc<Shared>, id: EndpointId, was_away: bool) {
    if !shared.links.begin_greeting(id) {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        loop {
            let told = shared.links.pictures.yours();
            if greet_once(&shared, id).await {
                // It forgot this device while they were apart. One that was here all along may
                // only not know of a new link yet.
                if was_away && let Err(error) = forget(&shared, id).await {
                    note(error);
                }
                lock(&shared.links.greeting).remove(&id);
                return;
            }
            if shared.links.end_greeting(id, told.as_ref()) {
                return;
            }
        }
    });
}

/// Replies with whether it doesn't know this device.
async fn greet_once(shared: &Arc<Shared>, id: EndpointId) -> bool {
    let Some(link) = shared.links.link(id) else {
        return false;
    };
    let ask = Ask::Greet {
        from: card(shared),
        gives: link.gives,
    };
    match request(shared, id, &ask).await {
        Ok(Answer::Card { from, gives }) => match update(shared, id, tidy(from), gives) {
            Ok(Answer::Card { .. }) => {
                let shared = shared.clone();
                tokio::spawn(async move { talk::deliver(&shared, id).await });
            }
            Err(error) => note(error),
            _ => {}
        },
        Ok(Answer::Stranger) => return true,
        Ok(_) | Err(_) => {}
    }
    false
}

/// A device that has just become this person's gets their messages, and a friend's gets those that
/// still wait. They leave a little later, because it may not know of the link yet.
fn copy_talks(shared: &Shared, before: Option<&Link>, now: &Link) {
    let talks = &shared.links.talks;
    let done = if !talk::is_own(shared, now) {
        talks.try_again(now.id, now.person.id)
    } else if before.is_some_and(|before| talk::is_own(shared, before)) {
        Ok(())
    } else {
        talks.copy_all(now.id)
    };
    if let Err(error) = done {
        note(error);
    }
}

/// After a device was linked again: sessions with its earlier rights end.
fn retire(shared: &Arc<Shared>, before: Option<Link>, now: &Link) {
    let Some(before) = before else { return };
    let shared = shared.clone();
    if before.gives == now.gives && (before.ai != now.ai || before.shares != now.shares) {
        let id = now.id;
        tokio::spawn(async move {
            // The answer to its invitation may still be on its way.
            tokio::time::sleep(Duration::from_secs(1)).await;
            shared.links.hang_up(id);
        });
        return;
    }
    if before.gives == Access::None || before.gives == now.gives {
        return;
    }
    tokio::spawn(async move {
        if let Err(error) = shared.workspace.dismiss(&subject(&before)).await {
            note(error);
        }
    });
}

async fn request(shared: &Arc<Shared>, id: EndpointId, ask: &Ask) -> Result<Answer, String> {
    put(&dial(shared, id.into()).await?, ask).await
}

async fn put(connection: &Connection, ask: &Ask) -> Result<Answer, String> {
    let exchange = async {
        let (mut send, mut receive) = connection
            .open_bi()
            .await
            .map_err(|error| error.to_string())?;
        say(&mut send, ask).await?;
        let _ = send.finish();
        hear(&mut receive).await
    };
    tokio::time::timeout(PATIENCE, exchange)
        .await
        .map_err(|_| "That device does not answer.".to_owned())?
}

async fn say(send: &mut SendStream, message: &impl Serialize) -> Result<(), String> {
    let text = serde_json::to_vec(message).unwrap_or_default();
    let length = u16::try_from(text.len()).map_err(|_| "The message is too long.")?;
    let mut bytes = length.to_be_bytes().to_vec();
    bytes.extend(text);
    send.write_all(&bytes)
        .await
        .map_err(|error| error.to_string())
}

async fn hear<T: DeserializeOwned>(receive: &mut RecvStream) -> Result<T, String> {
    let mut length = [0; 2];
    let broken = |_| "That device hung up.".to_owned();
    receive.read_exact(&mut length).await.map_err(broken)?;
    let length = u16::from_be_bytes(length);
    if length > MAX_MESSAGE {
        return Err("The message is too long.".into());
    }
    let mut text = vec![0; length.into()];
    receive.read_exact(&mut text).await.map_err(broken)?;
    serde_json::from_slice(&text)
        .map_err(|_| "That device has another version of Hyperlattice.".into())
}

/// Where a linked device's server answers here. A browser sends a host's cookies to all of its
/// ports, so this must be another host than the one of this machine's own server. Otherwise the
/// linked device would receive the user's session.
fn origin(port: u16) -> String {
    format!("http://localhost:{port}")
}

fn port_for(shared: &Shared, link: Option<&Link>) -> Result<u16, String> {
    if let Some(link) = link {
        return Ok(link.port);
    }
    let links = shared.links.links();
    let mut port = FIRST_PORT;
    while links.iter().any(|link| link.port == port) {
        port += 1;
    }
    free(port)
}

/// Removes a link on this side: its sessions end and its connections close.
async fn forget(shared: &Arc<Shared>, id: EndpointId) -> Result<(), String> {
    let Some(link) = shared.links.link(id) else {
        return Ok(());
    };
    shared
        .links
        .change(|saved| saved.links.retain(|link| link.id != id))?;
    shared.links.drop_pictures();
    shared.links.talks.drop_device(id)?;
    let (shared, name) = (shared.clone(), link.name.clone());
    tokio::spawn(async move {
        // The goodbye may still be on its way.
        tokio::time::sleep(Duration::from_secs(1)).await;
        if shared.links.link(id).is_none() {
            shared.links.hang_up(id);
        }
        if link.gives != Access::None
            && let Err(error) = shared.workspace.dismiss(&subject(&link)).await
        {
            note(error);
        }
    });
    note(format!("unlinked {name} ({id})"));
    Ok(())
}

fn read_ticket(link: &str) -> Result<Ticket, String> {
    link.trim()
        .strip_prefix(LINK)
        .and_then(|code| {
            BASE64_URL_SAFE_NO_PAD
                .decode(code.trim_end_matches('/'))
                .ok()
        })
        .and_then(|text| serde_json::from_slice::<Ticket>(&text).ok())
        .map(|ticket| Ticket {
            from: tidy(ticket.from),
            ..ticket
        })
        .ok_or_else(|| {
            "This is not an invitation link. It starts with hyperlattice://join/.".into()
        })
}

fn find(shared: &Shared, device: &str) -> Result<Link, String> {
    device
        .parse()
        .ok()
        .and_then(|id| shared.links.link(id))
        .ok_or_else(|| "This device isn't linked any more.".into())
}

pub(crate) fn view(shared: &Shared) -> View {
    let Card { person, name, .. } = card(shared);
    let (picture, pictures) = shared.links.pictures.view();
    let now = Utc::now();
    let (links, invites) = {
        let saved = lock(&shared.links.saved);
        (saved.links.clone(), saved.invites.clone())
    };
    View {
        person,
        name,
        paused: shared.settings().paused,
        picture,
        pictures,
        devices: links
            .into_iter()
            .map(|link| LinkedDevice {
                online: shared.links.live(link.id).is_some(),
                id: link.id.to_string(),
                person: link.person,
                name: link.name,
                gives: link.gives,
                gets: link.gets,
                ai: link.ai,
                shares: link.shares,
                origin: origin(link.port),
            })
            .collect(),
        invites: invites
            .into_iter()
            .filter(|invite| invite.expires_at > now)
            .map(|invite| DeviceInvite {
                id: invite.id,
                access: invite.access,
                expires_at: invite.expires_at,
                link: None,
            })
            .collect(),
    }
}

pub(crate) async fn invite(
    shared: &Arc<Shared>,
    access: Access,
    ai: Vec<String>,
    shares: BTreeMap<String, Share>,
) -> Result<Value, String> {
    if access == Access::None {
        return Err("Choose what the other device may do here.".into());
    }
    let ai = kept(access, chosen(ai)?);
    let mut secret = [0; 24];
    getrandom::fill(&mut secret).map_err(|error| error.to_string())?;
    let secret = BASE64_URL_SAFE_NO_PAD.encode(secret);
    let invite = Invite {
        id: Uuid::new_v4(),
        secret: digest(&secret),
        access,
        ai,
        shares: kept(access, shares),
        expires_at: Utc::now() + chrono::Duration::hours(INVITE_HOURS),
    };
    shared
        .links
        .change(|saved| saved.invites.push(invite.clone()))?;
    let endpoint = endpoint(shared).await?;
    // Knowing the relay makes the first connection quicker, but the key alone is enough.
    let _ = tokio::time::timeout(Duration::from_secs(5), endpoint.online()).await;
    let ticket = Ticket {
        to: endpoint.id(),
        via: endpoint.addr().relay_urls().next().cloned(),
        secret,
        from: Card {
            picture: None,
            ..card(shared)
        },
        access,
    };
    let code = BASE64_URL_SAFE_NO_PAD.encode(serde_json::to_vec(&ticket).unwrap_or_default());
    Ok(json(&DeviceInvite {
        id: invite.id,
        access,
        expires_at: invite.expires_at,
        link: Some(format!("{LINK}{code}")),
    }))
}

pub(crate) fn withdraw(shared: &Shared, id: Uuid) -> Result<(), String> {
    shared
        .links
        .change(|saved| saved.invites.retain(|invite| invite.id != id))
}

/// What an invitation offers. Doesn't use it.
pub(crate) fn offer(link: &str) -> Result<Offer, String> {
    let ticket = read_ticket(link)?;
    Ok(Offer {
        person: ticket.from.person.name,
        device: ticket.from.name,
        access: ticket.access,
    })
}

pub(crate) async fn accept(
    shared: &Arc<Shared>,
    link: &str,
    gives: Access,
    ai: Vec<String>,
) -> Result<Value, String> {
    let ai = chosen(ai)?;
    let ticket = read_ticket(link)?;
    let id = ticket.to;
    if id == lock(&shared.links.saved).key.public() {
        return Err("This invitation is from this device. Open it on the other one.".into());
    }
    let before = shared.links.link(id);
    let gives = match (&before, ticket.access) {
        // Both devices are the same person's, so each may do everything on the other.
        (_, Access::Owner) => Access::Owner,
        (Some(link), _) if link.gives != Access::None => link.gives,
        _ => gives,
    };
    let ask = Ask::Join {
        secret: ticket.secret,
        from: card(shared),
        gives,
    };
    let mut to = EndpointAddr::from(id);
    if let Some(relay) = ticket.via {
        to = to.with_relay_url(relay);
    }
    let connection = dial(shared, to).await?;
    let answer = put(&connection, &ask).await?;
    let (from, gets) = match answer {
        Answer::Card { from, gives } => (tidy(from), gives),
        Answer::Refused { reason } => return Err(reason),
        Answer::Code { .. } | Answer::Picture { .. } | Answer::Done | Answer::Stranger => {
            return Err("That device gave no answer.".into());
        }
    };
    let port = port_for(shared, before.as_ref())?;
    let mut link = Link {
        id,
        name: from.name,
        gives,
        gets,
        ai: kept(gives, ai),
        shares: kept(
            gives,
            before
                .as_ref()
                .map(|link| link.shares.clone())
                .unwrap_or_default(),
        ),
        hidden: kept(
            gives,
            before
                .as_ref()
                .map(|link| link.hidden.clone())
                .unwrap_or_default(),
        ),
        port,
        person: from.person.clone(),
    };
    shared.links.change(|saved| {
        if gives == Access::Owner {
            saved.person = from.person.id;
        } else {
            link.person.id = saved.person_of(id, from.person.id);
        }
        saved.links.retain(|link| link.id != id);
        saved.links.push(link.clone());
    })?;
    if gives == Access::Owner && shared.settings().person.is_none() {
        shared.change_settings(|settings| settings.person = Some(from.person.name))?;
    }
    note(format!("linked with {} ({id})", link.name));
    copy_talks(shared, before.as_ref(), &link);
    if before.is_none() {
        shared.links.remember(&connection);
    }
    shared.links.drop_pictures();
    pictures::hear(shared, id, link.person.id, from.picture);
    retire(shared, before, &link);
    serve(shared, &link);
    Ok(json(&view(shared)))
}

/// An address that signs this user in to a linked device.
pub(crate) async fn sign_in(shared: &Arc<Shared>, device: &str) -> Result<String, String> {
    let link = find(shared, device)?;
    match request(shared, link.id, &Ask::SignIn).await? {
        Answer::Code { code } => Ok(format!("{}/pair#token={code}", origin(link.port))),
        Answer::Refused { reason } => Err(reason),
        Answer::Card { .. } | Answer::Picture { .. } | Answer::Done | Answer::Stranger => {
            Err("That device gave no answer.".into())
        }
    }
}

pub(crate) async fn unlink(shared: &Arc<Shared>, device: &str) -> Result<(), String> {
    let link = find(shared, device)?;
    // If it is away, it finds out when it comes back.
    if shared.links.live(link.id).is_some() {
        let _ = request(shared, link.id, &Ask::Unlink).await;
    }
    forget(shared, link.id).await
}

/// Signs this machine's user in to their own server.
pub(crate) async fn open(workspace: &Workspace) -> Result<String, String> {
    let port = workspace.port().await?;
    let code = workspace
        .admit(Visitor {
            label: "Hyperlattice",
            subject: "one-time-token",
            scopes: &[],
        })
        .await?;
    Ok(format!("http://127.0.0.1:{port}/pair#token={code}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) struct Device {
        pub dir: tempfile::TempDir,
        pub links: Links,
    }

    pub(super) fn home(dir: &tempfile::TempDir) -> Home {
        Home {
            config: dir.path().join("config"),
            data: dir.path().join("data"),
        }
    }

    pub(super) fn device() -> Device {
        let dir = tempfile::tempdir().unwrap();
        let links = Links::load(&home(&dir), false).unwrap();
        Device { dir, links }
    }

    #[test]
    fn slow_background_greetings_do_not_overlap_or_block_other_devices() {
        let device = device();
        let first = device.link(Access::Guest, &[]);
        let second = device.link(Access::Guest, &[]);
        assert!(device.links.begin_greeting(first));
        assert!(!device.links.begin_greeting(first));
        assert!(device.links.begin_greeting(second));
        lock(&device.links.greeting).remove(&first);
        assert!(device.links.begin_greeting(first));
    }

    impl Device {
        pub fn link(&self, gives: Access, ai: &[&str]) -> EndpointId {
            let id = SecretKey::generate().public();
            let link = Link {
                id,
                person: person(),
                name: "Laptop".into(),
                gives,
                gets: Access::Guest,
                ai: ids(ai),
                shares: BTreeMap::new(),
                hidden: BTreeMap::new(),
                port: 1,
            };
            self.links.change(|saved| saved.links.push(link)).unwrap();
            id
        }

        fn invite(&self, access: Access, ai: &[&str]) {
            let invite = Invite {
                id: Uuid::new_v4(),
                secret: digest("secret"),
                access,
                ai: kept(access, chosen(ids(ai)).unwrap()),
                shares: BTreeMap::new(),
                expires_at: Utc::now() + chrono::Duration::hours(1),
            };
            self.links
                .change(|saved| saved.invites.push(invite))
                .unwrap();
        }

        fn redeem(&self, peer: EndpointId) -> Link {
            self.redeem_as(peer, person())
        }

        fn redeem_as(&self, peer: EndpointId, person: Person) -> Link {
            let card = Card {
                person,
                name: "Laptop".into(),
                picture: None,
            };
            let secret = digest("secret");
            self.links
                .change(|saved| redeem(saved, &secret, peer, card, Access::Guest, 1))
                .unwrap()
                .unwrap()
        }

        /// What the server reads.
        fn written(&self) -> Value {
            let file = home(&self.dir).data.join("workspace").join(SHARED_AI);
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
        }

        fn sharing(&self) -> Value {
            let file = home(&self.dir).data.join("workspace").join(SHARING);
            serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
        }

        pub fn restart(self) -> Self {
            let links = Links::load(&home(&self.dir), false).unwrap();
            Self {
                dir: self.dir,
                links,
            }
        }
    }

    fn person() -> Person {
        Person {
            id: Uuid::new_v4(),
            name: "Sam".into(),
        }
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| (*id).to_owned()).collect()
    }

    #[test]
    fn a_link_starts_with_what_its_invitation_chose() {
        let device = device();
        device.invite(Access::Guest, &["claudeAgent", "codex", "claudeAgent"]);
        let device = device.restart();
        let peer = SecretKey::generate().public();
        assert_eq!(device.redeem(peer).ai, ["claudeAgent", "codex"]);
        assert_eq!(
            device.written(),
            json!({peer.to_string(): ["claudeAgent", "codex"]})
        );

        // Linking again replaces the choice, also with nothing.
        device.invite(Access::Guest, &[]);
        device.redeem(peer);
        assert_eq!(device.written(), json!({peer.to_string(): []}));
    }

    #[test]
    fn only_guests_have_a_list() {
        let device = device();
        device.invite(Access::Owner, &["codex"]);
        let own = SecretKey::generate().public();
        assert!(device.redeem(own).ai.is_empty());
        let shut_out = device.link(Access::None, &[]);
        let guest = device.link(Access::Guest, &[]);
        let all = [own, shut_out, guest].map(|id| id.to_string());
        device.links.share_ai(&all, ids(&["codex"])).unwrap();
        assert_eq!(device.written(), json!({guest.to_string(): ["codex"]}));
        assert!(device.links.link(own).unwrap().ai.is_empty());
    }

    #[test]
    fn sharing_changes_every_named_device_or_none() {
        let device = device();
        let [one, two, other] = [(); 3].map(|()| device.link(Access::Guest, &["codex"]));
        let before = device.written();
        let stranger = SecretKey::generate().public().to_string();
        for devices in [
            vec![one.to_string(), stranger],
            vec!["nonsense".to_owned(), one.to_string()],
        ] {
            assert!(device.links.share_ai(&devices, Vec::new()).is_err());
            assert_eq!(device.written(), before);
            assert_eq!(device.links.link(one).unwrap().ai, ["codex"]);
        }

        let both = [one.to_string(), two.to_string()];
        device
            .links
            .share_ai(&both, ids(&["claudeAgent", "claudeAgent"]))
            .unwrap();
        let after = json!({
            one.to_string(): ["claudeAgent"],
            two.to_string(): ["claudeAgent"],
            other.to_string(): ["codex"],
        });
        assert_eq!(device.written(), after);
        assert_eq!(device.restart().written(), after);
    }

    #[test]
    fn ids_that_the_server_would_not_accept_are_refused() {
        let long = "a".repeat(MAX_AI_ID + 1);
        for id in [
            "", " codex", "1codex", "../codex", "codex\n", "cödex", &long,
        ] {
            assert!(chosen(ids(&[id])).is_err(), "{id:?}");
        }
        let many: Vec<_> = (0..=MAX_AI).map(|n| format!("codex_{n}")).collect();
        assert!(chosen(many).is_err());
        assert_eq!(
            chosen(ids(&["codex-2", "a_B"])).unwrap(),
            ["codex-2", "a_B"]
        );
    }

    #[test]
    fn new_threads_only_counts_from_joining_not_from_the_invitation() {
        let device = device();
        device.invite(Access::Guest, &[]);
        let asked = Utc::now() - chrono::Duration::hours(20);
        device
            .links
            .change(|saved| {
                saved.invites[0].shares = from_now(vec!["app".into()], false);
                saved.invites[0].shares.get_mut("app").unwrap().since = asked;
            })
            .unwrap();
        let joining = Utc::now();
        let link = device.redeem(SecretKey::generate().public());
        assert!(link.shares["app"].since >= joining);
        assert!(!link.shares["app"].past);
    }

    #[test]
    fn a_hidden_thread_stays_hidden_when_its_project_is_shared_again() {
        let device = device();
        let guest = device.link(Access::Guest, &[]);
        let to = [guest.to_string()];
        let share = |sees| device.links.share_project(&to, "app", sees).unwrap();
        share(Sees::All);
        device
            .links
            .share_thread(&to, "app", "secret", false)
            .unwrap();
        for sees in [Sees::New, Sees::All, Sees::Nothing] {
            share(sees);
        }
        assert!(device.links.link(guest).unwrap().shares.is_empty());
        share(Sees::All);
        let shares = device.links.link(guest).unwrap().shares;
        assert!(shares["app"].hide.contains("secret"));
    }

    #[test]
    fn showing_a_thread_survives_unshare_and_a_new_invitation() {
        let device = device();
        let guest = device.link(Access::Guest, &[]);
        let to = [guest.to_string()];
        let share = |sees| device.links.share_project(&to, "app", sees).unwrap();
        share(Sees::All);
        device
            .links
            .share_thread(&to, "app", "secret", false)
            .unwrap();
        share(Sees::Nothing);
        device.invite(Access::Guest, &[]);
        device
            .links
            .change(|saved| {
                saved.invites[0].shares = from_now(vec!["app".into()], true);
            })
            .unwrap();
        device.redeem(guest);
        device
            .links
            .share_thread(&to, "app", "secret", true)
            .unwrap();
        share(Sees::Nothing);
        share(Sees::All);
        let link = device.links.link(guest).unwrap();
        assert!(
            !link.shares["app"].hide.contains("secret"),
            "unhiding must stick after the project is shared again: {:?}",
            link.shares["app"].hide
        );
        assert!(!link.hidden.contains_key("app"));
    }

    #[test]
    fn unsharing_clears_a_saved_hide_list_when_nothing_is_hidden() {
        let device = device();
        let guest = device.link(Access::Guest, &[]);
        let to = [guest.to_string()];
        let share = |sees| device.links.share_project(&to, "app", sees).unwrap();
        share(Sees::All);
        device
            .links
            .change(|saved| {
                saved.links[0]
                    .hidden
                    .insert("app".into(), ["secret".into()].into());
            })
            .unwrap();
        share(Sees::Nothing);
        share(Sees::All);
        let link = device.links.link(guest).unwrap();
        assert!(
            !link.shares["app"].hide.contains("secret"),
            "a thread that was shown must not become hidden again: {:?}",
            link.shares["app"].hide
        );
    }

    #[test]
    fn projects_from_before_the_choice_show_new_threads_only() {
        let device = device();
        let guest = device.link(Access::Guest, &[]);
        let own = device.link(Access::Owner, &[]);
        let old = home(&device.dir)
            .data
            .join("workspace")
            .join(SHARED_PROJECTS);
        std::fs::write(&old, r#"["app"]"#).unwrap();
        let updating = Utc::now();
        let device = device.restart();
        let share = &device.links.link(guest).unwrap().shares["app"];
        assert!(!share.past && share.since >= updating);
        assert!(device.links.link(own).unwrap().shares.is_empty());
        assert!(!old.exists());
    }

    #[test]
    fn a_device_cannot_join_as_someone_who_is_known() {
        let device = device();
        let [first, second] = [(); 2].map(|()| SecretKey::generate().public());
        let sam = person();
        device.invite(Access::Guest, &["codex"]);
        assert_eq!(device.redeem_as(first, sam.clone()).person.id, sam.id);
        device.invite(Access::Guest, &[]);
        let other = device.redeem_as(second, sam.clone()).person;
        assert_ne!(other.id, sam.id);
        assert_eq!(other.name, sam.name);
        // The same device is still the same person, also after a restart.
        let device = device.restart();
        device.invite(Access::Guest, &[]);
        assert_eq!(device.redeem_as(second, sam.clone()).person.id, other.id);
        device.invite(Access::Guest, &[]);
        assert_eq!(
            device.redeem_as(first, sam).person.id,
            first_id(&device, first)
        );

        // Nor as the person here, whose ID every linked device knows.
        let me = Person {
            id: lock(&device.links.saved).person,
            name: "Me".into(),
        };
        device.invite(Access::Guest, &[]);
        let third = SecretKey::generate().public();
        assert_ne!(device.redeem_as(third, me.clone()).person.id, me.id);
        device.invite(Access::Owner, &[]);
        assert_eq!(device.redeem_as(third, me.clone()).person.id, me.id);
    }

    #[test]
    fn a_linked_device_cannot_turn_into_someone_else() {
        let device = device();
        let [sam, eve] = [(); 2].map(|()| device.link(Access::Guest, &[]));
        // Links from before the check are known after a start.
        let device = device.restart();
        let person_of = |id| device.links.link(id).unwrap().person;
        let says = |peer, person: &Person| {
            let from = Card {
                person: person.clone(),
                name: "Laptop".into(),
                picture: None,
            };
            let gives = Access::Guest;
            device
                .links
                .change(|saved| introduce(saved, peer, from, gives))
                .unwrap();
        };
        let (was, theirs) = (person_of(eve), person_of(sam));
        says(eve, &theirs);
        assert_eq!(person_of(eve).id, was.id);
        // Their messages stay here after they unlink, so their ID isn't free either.
        device
            .links
            .change(|saved| saved.links.retain(|link| link.id != sam))
            .unwrap();
        says(eve, &theirs);
        assert_eq!(person_of(eve).id, was.id);
        // Becoming one of a new person's devices is fine.
        let new = person();
        says(eve, &new);
        assert_eq!(person_of(eve).id, new.id);
    }

    #[test]
    fn a_pause_grants_nothing_until_it_ends() {
        let device = device();
        let guest = device.link(Access::Guest, &["codex"]);
        let to = [guest.to_string()];
        device.links.share_project(&to, "app", Sees::All).unwrap();
        let (ai, sharing) = (device.written(), device.sharing());
        assert_ne!(sharing, json!({}));
        device.links.pause(true).unwrap();
        assert_eq!((device.written(), device.sharing()), (json!({}), json!({})));
        // Neither a change nor a new link ends it.
        device.links.share_ai(&to, ids(&["claudeAgent"])).unwrap();
        device.links.share_ai(&to, ids(&["codex"])).unwrap();
        device.invite(Access::Guest, &["codex"]);
        device.redeem(SecretKey::generate().public());
        assert_eq!((device.written(), device.sharing()), (json!({}), json!({})));
        device.links.pause(false).unwrap();
        assert_eq!(device.written()[guest.to_string()], ai[guest.to_string()]);
        assert_eq!(
            device.sharing()[guest.to_string()],
            sharing[guest.to_string()]
        );
        // It lasts over a restart.
        let links = Links::load(&home(&device.dir), true).unwrap();
        assert!(!links.links().is_empty());
        assert_eq!((device.written(), device.sharing()), (json!({}), json!({})));
    }

    #[test]
    fn a_pause_that_cannot_be_written_shares_nothing() {
        let device = device();
        device.link(Access::Guest, &["codex"]);
        let folder = home(&device.dir).data.join("workspace");
        std::fs::remove_file(folder.join(SHARED_AI)).unwrap();
        std::fs::create_dir_all(folder.join(SHARED_AI).join("in the way")).unwrap();
        assert!(device.links.pause(true).is_err());
        assert!(!folder.join(SHARING).exists());
    }

    fn first_id(device: &Device, id: EndpointId) -> Uuid {
        device.links.link(id).unwrap().person.id
    }

    #[test]
    fn an_unlinked_device_disappears() {
        let device = device();
        let [stays, goes] = [(); 2].map(|()| device.link(Access::Guest, &["codex"]));
        device
            .links
            .change(|saved| saved.links.retain(|link| link.id != goes))
            .unwrap();
        assert_eq!(device.written(), json!({stays.to_string(): ["codex"]}));
    }

    #[test]
    fn links_from_before_the_choice_have_none() {
        let device = device();
        let guest = device.link(Access::Guest, &["codex"]);
        device.invite(Access::Guest, &["codex"]);
        let file = home(&device.dir).folder().join("links.json");
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        for list in ["links", "invites"] {
            saved[list][0].as_object_mut().unwrap().remove("ai");
        }
        std::fs::write(&file, saved.to_string()).unwrap();
        // The start also replaces a file that grants more than the links do.
        let device = device.restart();
        assert_eq!(device.written(), json!({guest.to_string(): []}));
        assert!(device.redeem(guest).ai.is_empty());
    }

    #[test]
    fn nothing_changes_when_the_restriction_cannot_be_written() {
        let device = device();
        let guest = device.link(Access::Guest, &["codex"]);
        let file = home(&device.dir).data.join("workspace").join(SHARED_AI);
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("in the way")).unwrap();
        let guests = [guest.to_string()];
        assert!(
            device
                .links
                .share_ai(&guests, ids(&["claudeAgent"]))
                .is_err()
        );
        assert_eq!(device.links.link(guest).unwrap().ai, ["codex"]);
        assert!(Links::load(&home(&device.dir), false).is_err());
    }

    #[test]
    fn older_apps_can_leave_the_choice_out() {
        use crate::protocol::Call;
        let call = json!({"method": "invite_device", "params": {"access": "guest"}});
        let Call::InviteDevice { ai, .. } = serde_json::from_value(call).unwrap() else {
            panic!("another call");
        };
        assert!(ai.is_empty());
        let call = json!({"method": "accept_invite", "params": {"link": "x", "gives": "guest"}});
        let Call::AcceptInvite { ai, .. } = serde_json::from_value(call).unwrap() else {
            panic!("another call");
        };
        assert!(ai.is_empty());
    }
}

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
use crate::protocol::{Access, DeviceInvite, LinkedDevice, Links as View, Offer, Person};
use crate::server::{Home, Shared, create_private_folder, json, write_private};
use crate::workspace::{Visitor, Workspace, free};
use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use iroh::endpoint::{Connection, RecvStream, SendStream, presets};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayUrl, SecretKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

const PROTOCOL: &[u8] = b"hyperlattice/link/1";
const LINK: &str = "hyperlattice://join/";
const INVITE_HOURS: i64 = 24;
const MAX_MESSAGE: u16 = 8 * 1024;
const PATIENCE: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_secs(8);
/// Local addresses for linked devices start here.
const FIRST_PORT: u16 = 47430;
const CLOSED: u32 = 1;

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
    /// Where its server answers on this machine.
    port: u16,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Invite {
    id: Uuid,
    /// Only a digest of the secret is kept.
    secret: String,
    access: Access,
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
}

/// How a device introduces itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Card {
    person: Person,
    name: String,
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
    Done,
    /// The devices aren't linked, or not any more.
    Stranger,
    Refused {
        reason: String,
    },
}

pub(crate) struct Links {
    file: PathBuf,
    saved: Mutex<Saved>,
    endpoint: tokio::sync::Mutex<Option<Endpoint>>,
    connections: Mutex<HashMap<EndpointId, Vec<Connection>>>,
    /// Links whose local address is being served.
    served: Mutex<HashSet<EndpointId>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn digest(secret: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(secret))
}

/// Names come from other people, so they are cut to a sensible size.
fn tidy(mut card: Card) -> Card {
    let short = |text: &str| {
        let text: String = text.chars().filter(|c| !c.is_control()).take(60).collect();
        let text = text.trim().to_owned();
        if text.is_empty() {
            "Unnamed".into()
        } else {
            text
        }
    };
    card.name = short(&card.name);
    card.person.name = short(&card.person.name);
    card
}

fn subject(link: &Link) -> String {
    let kind = match link.gives {
        Access::Owner => "device",
        Access::Guest | Access::None => "guest",
    };
    format!("hyperlattice-{kind}:{}", link.id)
}

impl Links {
    pub fn load(home: &Home) -> Result<Self, String> {
        let file = home.folder().join("links.json");
        let saved = match std::fs::read(&file) {
            Ok(text) => serde_json::from_slice(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Saved {
                key: SecretKey::generate(),
                person: Uuid::new_v4(),
                links: Vec::new(),
                invites: Vec::new(),
            },
            Err(error) => return Err(format!("{}: {error}", file.display())),
        };
        Ok(Self {
            file,
            saved: Mutex::new(saved),
            endpoint: tokio::sync::Mutex::default(),
            connections: Mutex::default(),
            served: Mutex::default(),
        })
    }

    /// Changes what is remembered. Nothing changes if it can't be written down.
    fn change<T>(&self, change: impl FnOnce(&mut Saved) -> T) -> Result<T, String> {
        let mut saved = lock(&self.saved);
        let before = (saved.person, saved.links.clone(), saved.invites.clone());
        let now = Utc::now();
        saved.invites.retain(|invite| invite.expires_at > now);
        let result = change(&mut saved);
        let text = serde_json::to_vec_pretty(&*saved).unwrap_or_default();
        let written = self
            .file
            .parent()
            .map_or(Ok(()), create_private_folder)
            .and_then(|()| write_private(&self.file, &text));
        if let Err(error) = written {
            (saved.person, saved.links, saved.invites) = before;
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
    Card {
        person: Person {
            id: lock(&shared.links.saved).person,
            name: machine.owner.unwrap_or_else(|| machine.name.clone()),
        },
        name: machine.name,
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
                                let shared = shared.clone();
                                tokio::spawn(async move { greet(&shared, link.id).await });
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
    let link = shared.links.change(|saved| {
        let found = saved
            .invites
            .iter()
            .position(|invite| invite.secret == secret)?;
        let invite = saved.invites.remove(found);
        let mut person = from.person;
        if invite.access == Access::Owner {
            // The joining device becomes this person's, but it sent its card before that.
            person.id = saved.person;
        }
        let link = Link {
            id: peer,
            person,
            name: from.name,
            gives: invite.access,
            gets: gives,
            port,
        };
        saved.links.retain(|link| link.id != peer);
        saved.links.push(link.clone());
        Some(link)
    })?;
    let link = link.ok_or("This invitation was used or has expired. Ask for a new one.")?;
    note(format!("linked with {} ({peer})", link.name));
    if before.is_none() {
        shared.links.remember(connection);
    }
    retire(shared, before, &link);
    Ok(Answer::Card {
        from: card(shared),
        gives: link.gives,
    })
}

fn update(shared: &Shared, peer: EndpointId, from: Card, gives: Access) -> Result<Answer, String> {
    let Some(link) = shared.links.link(peer) else {
        return Ok(Answer::Stranger);
    };
    if link.name != from.name
        || link.gets != gives
        || link.person.id != from.person.id
        || link.person.name != from.person.name
    {
        shared.links.change(|saved| {
            if let Some(link) = saved.links.iter_mut().find(|link| link.id == peer) {
                link.person = from.person;
                link.name = from.name;
                link.gets = gives;
            }
        })?;
    }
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

async fn greet(shared: &Arc<Shared>, id: EndpointId) {
    let Some(link) = shared.links.link(id) else {
        return;
    };
    let ask = Ask::Greet {
        from: card(shared),
        gives: link.gives,
    };
    match request(shared, id, &ask).await {
        Ok(Answer::Card { from, gives }) => {
            if let Err(error) = update(shared, id, tidy(from), gives) {
                note(error);
            }
        }
        // It forgot this device while this one was away.
        Ok(Answer::Stranger) => {
            if let Err(error) = forget(shared, id).await {
                note(error);
            }
        }
        Ok(_) | Err(_) => {}
    }
}

/// After a device was linked again: sessions with its earlier rights end.
fn retire(shared: &Arc<Shared>, before: Option<Link>, now: &Link) {
    let Some(before) = before else { return };
    if before.gives == Access::None || before.gives == now.gives {
        return;
    }
    let shared = shared.clone();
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
    let Card { person, name } = card(shared);
    let now = Utc::now();
    let (links, invites) = {
        let saved = lock(&shared.links.saved);
        (saved.links.clone(), saved.invites.clone())
    };
    View {
        person,
        name,
        paused: shared.settings().paused,
        shared_projects: shared.workspace.shared(),
        devices: links
            .into_iter()
            .map(|link| LinkedDevice {
                online: shared.links.live(link.id).is_some(),
                id: link.id.to_string(),
                person: link.person,
                name: link.name,
                gives: link.gives,
                gets: link.gets,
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

pub(crate) async fn invite(shared: &Arc<Shared>, access: Access) -> Result<Value, String> {
    if access == Access::None {
        return Err("Choose what the other device may do here.".into());
    }
    let mut secret = [0; 24];
    getrandom::fill(&mut secret).map_err(|error| error.to_string())?;
    let secret = BASE64_URL_SAFE_NO_PAD.encode(secret);
    let invite = Invite {
        id: Uuid::new_v4(),
        secret: digest(&secret),
        access,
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
        from: card(shared),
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
) -> Result<Value, String> {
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
        Answer::Code { .. } | Answer::Done | Answer::Stranger => {
            return Err("That device gave no answer.".into());
        }
    };
    let port = port_for(shared, before.as_ref())?;
    let link = Link {
        id,
        name: from.name,
        gives,
        gets,
        port,
        person: from.person.clone(),
    };
    shared.links.change(|saved| {
        if gives == Access::Owner {
            saved.person = from.person.id;
        }
        saved.links.retain(|link| link.id != id);
        saved.links.push(link.clone());
    })?;
    if gives == Access::Owner && shared.settings().person.is_none() {
        shared.change_settings(|settings| settings.person = Some(from.person.name))?;
    }
    note(format!("linked with {} ({id})", link.name));
    if before.is_none() {
        shared.links.remember(&connection);
    }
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
        Answer::Card { .. } | Answer::Done | Answer::Stranger => {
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

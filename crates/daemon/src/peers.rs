//! A pairing grants read access in each direction. Only the machine owning the data
//! decides which of its worktrees a reader can see.

use crate::client::{self, Client};
use crate::protocol::{Call, Cursor, Invitation, Message, Paired, Status, Subscribed, VERSION};
use crate::route::{self, Address, Listener, Route};
use crate::server::{Home, Origin, Shared, json, write_private};
use crate::{hub, loops};
use chrono::Utc;
use hl_core::{EventBody, LoopOp, Machine, MachineId, Thread, Worktree};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

const RECONCILE: Duration = Duration::from_secs(3);
const DEADLINE: Duration = Duration::from_secs(30);
const OFFLINE: &str = "the machine is offline";

#[derive(Clone, Serialize, Deserialize)]
struct Pairing {
    incoming: [u8; 32],
    outgoing: String,
    address: Option<Address>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Peer {
    machine: Machine,
    pairing: Option<Pairing>,
    cursor: Option<Cursor>,
    threads: Vec<Thread>,
    trees: Vec<Worktree>,
}

impl Peer {
    fn new(mut machine: Machine, pairing: Option<Pairing>) -> Self {
        machine.online = false;
        machine.last_seen = pairing.as_ref().map(|_| Utc::now());
        Self {
            machine,
            pairing,
            cursor: None,
            threads: vec![],
            trees: vec![],
        }
    }
}

type Request = (Call, oneshot::Sender<Result<Value, String>>);

#[derive(Default)]
struct Registry {
    peers: HashMap<MachineId, Peer>,
    requests: HashMap<MachineId, mpsc::Sender<Request>>,
    invitation: Option<Invitation>,
}

#[derive(Default)]
pub struct Peers {
    registry: Mutex<Registry>,
    listener: tokio::sync::Mutex<Listener>,
    changed: watch::Sender<()>,
}

impl Peers {
    pub fn settings_changed(&self, enabled: bool) {
        if !enabled {
            self.lock().invitation = None;
        }
        self.changed.send_replace(());
    }

    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load(home: &Home) -> Result<Self, String> {
        let peers = Self::default();
        match std::fs::read(home.folder().join("peers.json")) {
            Ok(bytes) => {
                let saved: Vec<Peer> =
                    serde_json::from_slice(&bytes).map_err(|_| "cannot read peers.json")?;
                for mut peer in saved {
                    peer.machine.online = false;
                    peers.lock().peers.insert(peer.machine.id, peer);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read peers.json: {e}")),
        }
        Ok(peers)
    }
}

impl Registry {
    fn save(&self, home: &Home) -> Result<(), String> {
        let saved: Vec<_> = self
            .peers
            .values()
            .filter(|p| p.pairing.is_some())
            .collect();
        let bytes = serde_json::to_vec(&saved).map_err(|_| "cannot encode paired machines")?;
        write_private(&home.folder().join("peers.json"), &bytes)
            .map_err(|e| format!("cannot save peers.json: {e}"))
    }

    fn add(&mut self, shared: &Shared, machine: Machine, pairing: Pairing) -> Result<(), String> {
        let id = machine.id;
        if id == shared.machine || self.peers.contains_key(&id) {
            return Err("this machine is already known".into());
        }
        let peer = Peer::new(machine, Some(pairing));
        shared.peers.changed.send_replace(());
        let status = peer.machine.clone();
        self.peers.insert(id, peer);
        if let Err(e) = self.save(&shared.home) {
            self.peers.remove(&id);
            return Err(e);
        }
        shared.push(Message::Machine(status));
        Ok(())
    }
}

fn secret() -> String {
    Uuid::new_v4().simple().to_string()
}

pub fn authenticate(shared: &Shared, token: &str) -> Option<MachineId> {
    if !shared.settings().accept_peers {
        return None;
    }
    let digest: [u8; 32] = Sha256::digest(token).into();
    shared
        .peers
        .lock()
        .peers
        .iter()
        .find_map(|(id, p)| (p.pairing.as_ref()?.incoming == digest).then_some(*id))
}

pub fn welcomes(shared: &Shared, id: MachineId) -> bool {
    id != shared.machine && hub::members(shared).iter().any(|m| m.id == id)
}

pub async fn ended(shared: &Shared, id: MachineId, origin: Origin) {
    let mut changed = shared.peers.changed.subscribe();
    let key = || {
        shared
            .peers
            .lock()
            .peers
            .get(&id)
            .and_then(|p| p.pairing.as_ref().map(|p| p.incoming))
    };
    let initial = key();
    loop {
        let allowed = match origin {
            Origin::Remote(_) => {
                initial.is_some() && initial == key() && shared.settings().accept_peers
            }
            Origin::Member(_) => welcomes(shared, id),
            Origin::Local => false,
        };
        if !allowed || changed.changed().await.is_err() {
            return;
        }
    }
}

pub fn pair(
    shared: &Arc<Shared>,
    code: &str,
    machine: Machine,
    token: String,
    addresses: &[SocketAddr],
) -> Result<Paired, String> {
    let settings = shared.settings();
    let mut registry = shared.peers.lock();
    if !settings.accept_peers
        || !registry.invitation.as_ref().is_some_and(|i| {
            i.expires_at > Utc::now() && Sha256::digest(code) == Sha256::digest(&i.code)
        })
    {
        return Err("the invitation is invalid or expired".into());
    }
    let mine = secret();
    let pairing = Pairing {
        incoming: Sha256::digest(&mine).into(),
        outgoing: token,
        address: addresses
            .iter()
            .copied()
            .find(|a| a.port() != 0 && route::is_private(a.ip()))
            .map(Address::from),
    };
    registry.add(shared, machine, pairing)?;
    registry.invitation = None;
    drop(registry);
    Ok(Paired {
        machine: shared.machine(),
        token: mine,
        addresses: vec![],
    })
}

pub fn threads(shared: &Shared) -> Vec<Thread> {
    shared
        .peers
        .lock()
        .peers
        .values()
        .flat_map(|p| p.threads.iter().cloned())
        .collect()
}

pub fn worktrees(shared: &Shared) -> Vec<Worktree> {
    shared
        .peers
        .lock()
        .peers
        .values()
        .flat_map(|p| p.trees.iter().cloned())
        .collect()
}

pub fn machines(shared: &Shared) -> Vec<Machine> {
    shared
        .peers
        .lock()
        .peers
        .values()
        .map(|p| p.machine.clone())
        .collect()
}

async fn listen(shared: &Arc<Shared>) -> Result<Vec<SocketAddr>, String> {
    let mut settings = shared.settings();
    if !settings.accept_peers {
        settings.accept_peers = true;
        shared.save_settings(settings.clone())?;
    }
    let addresses = shared
        .peers
        .listener
        .lock()
        .await
        .update(shared, &settings)
        .await;
    if addresses.is_empty() {
        return Err("the peer port is busy. Choose another in settings".into());
    }
    Ok(addresses)
}

pub async fn answer(shared: &Arc<Shared>, call: Call) -> Result<Value, String> {
    match call {
        Call::Invite => {
            let addresses = listen(shared)
                .await?
                .into_iter()
                .filter(|a| !a.ip().is_loopback())
                .map(|a| a.to_string())
                .collect();
            let invitation = Invitation {
                code: secret(),
                addresses,
                expires_at: Utc::now() + chrono::Duration::minutes(10),
            };
            shared.peers.lock().invitation = Some(invitation.clone());
            Ok(json(&invitation))
        }
        Call::Join { address, code } => {
            let address = address.parse::<Address>()?;
            let route = route::dial(&address).await?;
            let token = secret();
            let addresses = listen(shared)
                .await?
                .into_iter()
                .filter(|a| !a.ip().is_loopback())
                .collect();
            let mut client = Client::over(route.wire);
            let paired: Paired = timeout(
                DEADLINE,
                client.call(Call::Pair {
                    code: code.trim().into(),
                    machine: shared.machine(),
                    token: token.clone(),
                    addresses,
                }),
            )
            .await
            .map_err(|_| OFFLINE)?
            .map_err(|_| "pairing failed. Check the address and request a new invitation")?;
            let pairing = Pairing {
                incoming: Sha256::digest(token).into(),
                outgoing: paired.token,
                address: Some(address),
            };
            shared
                .peers
                .lock()
                .add(shared, paired.machine.clone(), pairing)?;
            Ok(json(&paired.machine))
        }
        Call::Unpair { machine } => {
            let mut registry = shared.peers.lock();
            if registry
                .peers
                .get(&machine)
                .is_none_or(|p| p.pairing.is_none())
            {
                return Err("this machine is not paired directly".into());
            }
            if let Some(peer) = registry.peers.remove(&machine)
                && let Err(e) = registry.save(&shared.home)
            {
                registry.peers.insert(machine, peer);
                return Err(e);
            }
            registry.requests.remove(&machine);
            drop(registry);
            // Pairing again later must not bring this back.
            shared.change_settings(|settings| {
                settings.welcome.remove(&machine);
            })?;
            shared.push(Message::Forgotten(machine));
            shared.peers.changed.send_replace(());
            Ok(Value::Null)
        }
        _ => {
            let machine = match &call {
                Call::Changes(query) => query.machine,
                Call::Diff { machine, .. }
                | Call::File { machine, .. }
                | Call::Chat { machine, .. }
                | Call::Say { machine, .. }
                | Call::Begin { machine, .. }
                | Call::Begun { machine, .. } => *machine,
                _ => None,
            }
            .ok_or("choose a machine")?;
            let sender = shared
                .peers
                .lock()
                .requests
                .get(&machine)
                .cloned()
                .ok_or(OFFLINE)?;
            let (tx, rx) = oneshot::channel();
            sender
                .try_send((call, tx))
                .map_err(|_| "the peer is busy")?;
            timeout(DEADLINE, rx)
                .await
                .map_err(|_| OFFLINE)?
                .map_err(|_| OFFLINE)?
        }
    }
}

pub fn members_changed(shared: &Arc<Shared>) {
    shared.peers.changed.send_replace(());
}

pub fn start(shared: &Arc<Shared>) {
    let shared = shared.clone();
    tokio::spawn(async move {
        let mut changed = shared.peers.changed.subscribe();
        loop {
            shared
                .peers
                .listener
                .lock()
                .await
                .update(&shared, &shared.settings())
                .await;
            reconcile(&shared);
            tokio::select! {
                _ = changed.changed() => {}
                () = sleep(RECONCILE) => {}
            }
        }
    });
}

fn reconcile(shared: &Arc<Shared>) {
    let members = hub::members(shared);
    let mut registry = shared.peers.lock();
    registry.peers.retain(|id, p| {
        if p.pairing.is_some() || members.iter().any(|m| m.id == *id) {
            return true;
        }
        shared.push(Message::Forgotten(*id));
        false
    });
    let Registry {
        peers, requests, ..
    } = &mut *registry;
    requests.retain(|id, tx| peers.contains_key(id) && !tx.is_closed());
    for member in &members {
        if member.id != shared.machine {
            peers.entry(member.id).or_insert_with(|| {
                let peer = Peer::new(member.clone(), None);
                shared.push(Message::Machine(peer.machine.clone()));
                peer
            });
        }
    }
    for (&id, peer) in peers.iter() {
        if requests.contains_key(&id) {
            continue;
        }
        let direct = peer.pairing.clone().filter(|p| p.address.is_some());
        let relay = members.iter().any(|m| m.id == id && m.online);
        if direct.is_none() && !relay {
            continue;
        }
        let (tx, mut rx) = mpsc::channel(16);
        requests.insert(id, tx.clone());
        let shared = shared.clone();
        tokio::spawn(async move {
            let started = tokio::time::Instant::now();
            let connection = async {
                if let Some(Pairing {
                    address: Some(address),
                    outgoing,
                    ..
                }) = direct
                    && let Ok(route) = route::dial(&address).await
                {
                    if matches!(&address, Address::Ssh { .. })
                        || matches!(&address,Address::Direct{host,..} if host.parse::<std::net::IpAddr>().is_ok_and(|ip|ip.is_loopback())||host=="localhost")
                    {
                        tokio::select! {
                            _ = follow(&shared,id,route,outgoing.clone(),&mut rx) => {}
                            () = offer(&shared,&address,&outgoing) => {}
                        }
                    } else {
                        let _ = follow(&shared, id, route, outgoing, &mut rx).await;
                    }
                    return;
                }
                if relay && let Ok(wire) = hub::dial(&shared, id).await {
                    let _ = follow(
                        &shared,
                        id,
                        Route { wire, tunnel: None },
                        String::new(),
                        &mut rx,
                    )
                    .await;
                }
            };
            let revoked = async {
                let mut changed = shared.peers.changed.subscribe();
                while shared
                    .peers
                    .lock()
                    .requests
                    .get(&id)
                    .is_some_and(|s| s.same_channel(&tx))
                {
                    if changed.changed().await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! { ()=connection=>{}, ()=revoked=>{} }
            // Retry a lost established route immediately. Short-lived or failed
            // attempts still wait for reconciliation to avoid a tight retry loop.
            if disconnect(&shared, id, &tx) && started.elapsed() >= RECONCILE {
                shared.peers.changed.send_replace(());
            }
        });
    }
}

// SSH only forwards in one direction. Offer a second stream over the same
// authenticated transport instead of asking for remote port forwarding.
async fn offer(shared: &Arc<Shared>, address: &Address, token: &str) {
    loop {
        if let Ok(mut route) = route::dial(address).await {
            let request = crate::protocol::Request {
                id: 1,
                call: Call::Reverse {
                    token: token.to_owned(),
                },
            };
            if let Ok(text) = serde_json::to_string(&request)
                && route.wire.outgoing.send(text).await.is_ok()
                && let Ok(Some(reply)) = timeout(DEADLINE, route.wire.incoming.recv()).await
                && matches!(
                    serde_json::from_str::<Message>(&reply),
                    Ok(Message::Reply { id: 1, .. })
                )
            {
                crate::server::session(
                    route.wire,
                    shared.clone(),
                    Origin::Remote(std::net::Ipv4Addr::LOCALHOST.into()),
                )
                .await;
            }
        }
        sleep(Duration::from_secs(5)).await;
    }
}

pub async fn reverse(shared: &Arc<Shared>, id: MachineId, wire: crate::wire::Wire) {
    let (tx, mut rx) = mpsc::channel(16);
    let token = {
        let mut registry = shared.peers.lock();
        if registry.requests.get(&id).is_some_and(|s| !s.is_closed()) {
            return;
        }
        let Some(pairing) = registry.peers.get(&id).and_then(|p| p.pairing.as_ref()) else {
            return;
        };
        let token = pairing.outgoing.clone();
        registry.requests.insert(id, tx.clone());
        token
    };
    let _ = follow(shared, id, Route { wire, tunnel: None }, token, &mut rx).await;
    disconnect(shared, id, &tx);
}

async fn ask<T: DeserializeOwned>(client: &mut Client, call: Call) -> Result<T, ()> {
    timeout(DEADLINE, client.call(call))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn follow(
    shared: &Arc<Shared>,
    id: MachineId,
    route: Route,
    token: String,
    rx: &mut mpsc::Receiver<Request>,
) -> Result<(), ()> {
    let _tunnel = route.tunnel;
    let (mut client, version) = timeout(DEADLINE, Client::greet(route.wire, token))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    if version != VERSION {
        return Err(());
    }
    let after = shared.peers.lock().peers.get(&id).ok_or(())?.cursor.clone();
    let initial = snapshot(shared, id, &mut client).await?;
    let subscription: Subscribed = ask(
        &mut client,
        Call::Subscribe {
            after: after.or(Some(initial.clone())),
        },
    )
    .await?;
    let mut cursor = subscription.cursor;
    let mut refresh = tokio::time::interval(Duration::from_secs(5));
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    refresh.reset();
    if subscription.reset {
        refresh.reset_immediately();
    }
    loop {
        tokio::select! {
            _ = refresh.tick() => {
                snapshot(shared,id,&mut client).await?;
            }
            request = rx.recv() => {
                let (call,reply) = request.ok_or(())?;
                let starting = matches!(call, Call::Begin { .. } | Call::Begun { .. });
                let response = timeout(DEADLINE,client.call::<Value>(call)).await.map_err(|_|())?;
                let _ = reply.send(response.map_err(|error| match error {
                    // The person has to know why nothing started. It is still a stranger's text.
                    client::Error::Refused(reason) if starting => {
                        reason.chars().filter(|c| !c.is_control()).take(200).collect()
                    }
                    _ => "the peer could not share this change".into(),
                }));
            }
            message = client.next() => match message.map_err(|_|())? {
                Message::Reset(next) => {
                    cursor = next;
                    refresh.reset_immediately();
                }
                Message::Event(event) if event.seq > cursor.seq => {
                    cursor.seq = event.seq;
                    if let EventBody::Loop {op} = event.body {
                        loops::receive(shared,id,vec![op]).await;
                    } else {
                        // Catch-up events belong on the timeline but must not roll a
                        // freshly loaded thread or branch back to an earlier state.
                        let current = cursor.log != initial.log || event.seq > initial.seq;
                        incoming(shared,id,event,current)?;
                    }
                }
                _ => return Err(()),
            }
        }
        shared.peers.lock().peers.get_mut(&id).ok_or(())?.cursor = Some(cursor.clone());
    }
}

// The peer server handles these three reads inline, in wire order. Keep a
// separate deadline for each reply, including any intervening subscription events.
async fn snapshot_data(
    client: &mut Client,
) -> Result<(Vec<Worktree>, Vec<Thread>, Vec<LoopOp>), ()> {
    let (trees, threads, ops) = timeout(DEADLINE, async {
        let trees = client.send(Call::Worktrees).await?;
        let threads = client.send(Call::Threads).await?;
        let ops = client.send(Call::LoopOps).await?;
        Ok::<_, client::Error>((client.reply(trees).await?, threads, ops))
    })
    .await
    .map_err(|_| ())?
    .map_err(|_| ())?;
    let threads = timeout(DEADLINE, client.reply(threads))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let ops = timeout(DEADLINE, client.reply(ops))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    Ok((trees, threads, ops))
}

async fn snapshot(shared: &Arc<Shared>, id: MachineId, client: &mut Client) -> Result<Cursor, ()> {
    let status: Status = ask(client, Call::Status).await?;
    if status.machine.id != id {
        return Err(());
    }
    let (trees, threads, ops) = snapshot_data(client).await?;
    if trees.iter().any(|t| t.machine != id || t.path.is_some())
        || threads.iter().any(|t| t.machine != id || t.cwd.is_some())
    {
        return Err(());
    }

    loops::receive(shared, id, ops).await;
    let mut registry = shared.peers.lock();
    let peer = registry.peers.get_mut(&id).ok_or(())?;
    peer.machine = Machine {
        online: true,
        last_seen: Some(Utc::now()),
        ..status.machine
    };
    peer.trees = trees;
    peer.threads = threads;
    shared.push(Message::Machine(peer.machine.clone()));
    let _ = registry.save(&shared.home);
    Ok(status.cursor)
}

fn incoming(
    shared: &Shared,
    id: MachineId,
    event: hl_core::Event,
    current: bool,
) -> Result<(), ()> {
    let mut registry = shared.peers.lock();
    let peer = registry.peers.get_mut(&id).ok_or(())?;
    match &event.body {
        EventBody::Thread(thread) if thread.machine == id && thread.cwd.is_none() => {
            if !current {
                return Ok(());
            }
            peer.threads.retain(|t| t.id != thread.id);
            peer.threads.push(thread.clone());
        }
        EventBody::Worktree(tree) if tree.machine == id && tree.path.is_none() => {
            if !current {
                return Ok(());
            }
            peer.trees.retain(|t| t.id != tree.id);
            peer.trees.push(tree.clone());
        }
        EventBody::Change(_) | EventBody::Attribution { .. } => {}
        _ => return Err(()),
    }
    shared.push(Message::PeerEvent { machine: id, event });
    Ok(())
}

fn disconnect(shared: &Shared, id: MachineId, tx: &mpsc::Sender<Request>) -> bool {
    let mut registry = shared.peers.lock();
    if registry
        .requests
        .get(&id)
        .is_some_and(|s| s.same_channel(tx))
    {
        registry.requests.remove(&id);
        if let Some(p) = registry.peers.get_mut(&id)
            && p.machine.online
        {
            p.machine.online = false;
            shared.push(Message::Machine(p.machine.clone()));
            let _ = registry.save(&shared.home);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Wire;

    #[tokio::test]
    async fn snapshot_sends_all_reads_before_any_reply_and_preserves_events() {
        let (wire, mut server) = Wire::pair();
        let mut client = Client::over(wire);
        let cursor = Cursor {
            log: "peer".into(),
            seq: 42,
        };
        {
            let mut data = std::pin::pin!(snapshot_data(&mut client));
            tokio::select! {
                biased;
                _ = &mut data => panic!("snapshot completed without replies"),
                () = std::future::ready(()) => {}
            }
            let mut ids = Vec::new();
            for expected in [Call::Worktrees, Call::Threads, Call::LoopOps] {
                let request: crate::protocol::Request =
                    serde_json::from_str(&server.incoming.try_recv().unwrap()).unwrap();
                assert_eq!(
                    std::mem::discriminant(&request.call),
                    std::mem::discriminant(&expected)
                );
                ids.push(request.id);
            }
            server
                .outgoing
                .try_send(serde_json::to_string(&Message::Reset(cursor.clone())).unwrap())
                .unwrap();
            for id in ids {
                let reply = Message::Reply {
                    id,
                    result: serde_json::json!([]),
                };
                server
                    .outgoing
                    .try_send(serde_json::to_string(&reply).unwrap())
                    .unwrap();
            }
            drop(server.outgoing);
            data.await.unwrap();
        }
        assert!(matches!(client.next().await, Ok(Message::Reset(next)) if next == cursor));
    }
}

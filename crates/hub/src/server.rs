//! Authenticated WebSocket rendezvous. Only the signed roster is durable.
use crate::keys::{OrganizationId, encode, random};
use crate::message::{Refusal::*, *};
use crate::roster::{Entry, Ledger, Roster};
use chrono::Utc;
use futures_util::StreamExt as _;
use hl_core::MachineId;
use rusqlite::{Connection, params};
use std::{
    collections::HashMap,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Semaphore, mpsc, oneshot, watch},
    time::{Instant, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message as Frame, protocol::WebSocketConfig},
};
use uuid::Uuid;

type Socket = WebSocketStream<TcpStream>;
type Result<T> = std::result::Result<T, Refusal>;
type Rooms = Arc<Mutex<Database>>;
const WAIT: Duration = Duration::from_secs(20);

struct Database {
    db: Connection,
    token: Option<String>,
    rooms: HashMap<OrganizationId, Room>,
}
struct Answer {
    socket: Socket,
    // Dropped when the relay closes, releasing the answering task and its permits.
    _done: oneshot::Sender<()>,
}
struct Room {
    ledger: Ledger,
    changed: watch::Sender<()>,
    online: HashMap<MachineId, mpsc::Sender<FromHub>>,
    calls: HashMap<Uuid, (MachineId, oneshot::Sender<Answer>)>,
    slots: Arc<Semaphore>,
    machines: HashMap<MachineId, Arc<Semaphore>>,
    traffic: HashMap<Option<MachineId>, Instant>,
}
impl Room {
    fn new(ledger: Ledger) -> Self {
        Self {
            ledger,
            changed: watch::channel(()).0,
            online: HashMap::new(),
            calls: HashMap::new(),
            slots: Arc::new(Semaphore::new(2048)),
            machines: HashMap::new(),
            traffic: HashMap::new(),
        }
    }
    fn batch(&self, seen: u64) -> Result<Option<FromHub>> {
        let entries = self
            .ledger
            .entries()
            .get(usize::try_from(seen).map_err(|_| Behind)?..)
            .ok_or(Behind)?;
        Ok((!entries.is_empty()).then(|| FromHub::Entries {
            from: seen,
            entries: entries.iter().take(BATCH).cloned().collect(),
        }))
    }
    fn delay(&mut self, sender: MachineId, size: usize) -> Instant {
        let now = Instant::now();
        let mut until = now;
        for (key, rate) in [(Some(sender), 4), (None, 16)] {
            let next = self.traffic.entry(key).or_insert(now);
            *next = now.max(*next)
                + Duration::from_nanos((size as u64 * 1_000_000_000) / (rate * 1024 * 1024));
            until = until.max(*next);
        }
        until
    }
}
fn lock(rooms: &Rooms) -> std::sync::MutexGuard<'_, Database> {
    rooms.lock().unwrap_or_else(|e| e.into_inner())
}
impl Database {
    fn open(
        path: &Path,
        anyone: bool,
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        std::fs::create_dir_all(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
        let file = path.join("setup-token");
        let token = if anyone {
            None
        } else {
            let token = match std::fs::read_to_string(&file) {
                Ok(value) => value.trim().to_owned(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    use std::io::Write as _;
                    let value = encode(&*random::<32>());
                    let mut temp = tempfile::NamedTempFile::new_in(path)?;
                    temp.write_all(value.as_bytes())?;
                    temp.persist_noclobber(file)?;
                    eprintln!("Hub setup token: {value}");
                    value
                }
                Err(e) => return Err(e.into()),
            };
            if token.is_empty() {
                return Err("empty setup token".into());
            }
            Some(token)
        };
        let db = Connection::open(path.join("hub.db"))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS entries(org TEXT, seq INTEGER, data TEXT NOT NULL, PRIMARY KEY(org,seq))")?;
        let mut rooms = HashMap::new();
        let mut lists = HashMap::<OrganizationId, Vec<Entry>>::new();
        {
            let mut stmt = db.prepare("SELECT org,seq,data FROM entries ORDER BY org,seq")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let id = OrganizationId::try_from(row.get::<_, String>(0)?)?;
                let list = lists.entry(id).or_default();
                if list.len() as i64 != row.get::<_, i64>(1)? {
                    return Err("missing hub entry".into());
                }
                list.push(serde_json::from_str(&row.get::<_, String>(2)?)?);
            }
        }
        for (id, list) in lists {
            rooms.insert(
                id,
                Room::new(Ledger::open(id, list).map_err(|e| e.to_string())?),
            );
        }
        Ok(Self { db, token, rooms })
    }
    fn room(&mut self, id: OrganizationId) -> Result<&mut Room> {
        self.rooms.get_mut(&id).ok_or(NotMember)
    }
    fn append(
        &mut self,
        id: OrganizationId,
        key: crate::keys::SignKey,
        entry: Entry,
        create: Option<Option<String>>,
    ) -> Result<()> {
        if (entry.at().map_err(|_| Invalid)? - Utc::now())
            .num_seconds()
            .unsigned_abs()
            > 300
        {
            return Err(Clock);
        }
        let seq = if let Some(token) = create {
            if self.token.is_some() && token != self.token {
                return Err(SetupToken);
            }
            if self.rooms.len() >= 1000 {
                return Err(Full);
            }
            let r = Roster::found(&entry).map_err(|_| Invalid)?;
            if r.id() != id || r.signer(&key).is_none() || self.rooms.contains_key(&id) {
                return Err(Invalid);
            }
            0
        } else {
            let mut r = self.room(id)?.ledger.roster().clone();
            if !r.accepts_write(key, &entry) {
                return Err(NotMember);
            }
            let seq = r.position().len;
            r.apply(&entry).map_err(|e| {
                if e == crate::roster::Invalid::NotNext {
                    Moved
                } else {
                    Invalid
                }
            })?;
            if r.machines() > 100 || r.open_invitations() > 1000 {
                return Err(Full);
            }
            seq
        };
        self.db
            .execute(
                "INSERT INTO entries VALUES(?1,?2,?3)",
                params![
                    id.to_string(),
                    i64::try_from(seq).map_err(|_| Full)?,
                    text(&entry)
                ],
            )
            .map_err(|_| Busy)?;
        if seq == 0 {
            self.rooms.insert(
                id,
                Room::new(Ledger::open(id, vec![entry]).map_err(|_| Invalid)?),
            );
            eprintln!("Created organization {id}");
        } else {
            let room = self.room(id)?;
            room.ledger.merge(seq, vec![entry]).map_err(|_| Invalid)?;
            room.changed.send_replace(());
        }
        Ok(())
    }
}

pub async fn serve(
    listen: SocketAddr,
    path: &Path,
    anyone: bool,
) -> std::result::Result<(), String> {
    let rooms = Arc::new(Mutex::new(
        Database::open(path, anyone).map_err(|e| e.to_string())?,
    ));
    let listener = TcpListener::bind(listen).await.map_err(|e| e.to_string())?;
    eprintln!(
        "Hub listening on {}",
        listener.local_addr().map_err(|e| e.to_string())?
    );
    let slots = Arc::new(Semaphore::new(4096));
    loop {
        let (tcp, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let rooms = rooms.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let config = WebSocketConfig::default()
                .max_frame_size(Some(MAX_FRAME))
                .max_message_size(Some(MAX_FRAME));
            let Ok(Ok(socket)) = timeout(
                WAIT,
                tokio_tungstenite::accept_async_with_config(tcp, Some(config)),
            )
            .await
            else {
                return;
            };
            let mut socket = Some(socket);
            if let Err(reason) = handle(&rooms, &mut socket).await
                && let Some(s) = socket.as_mut()
            {
                let _ = tell(s, FromHub::Refused(reason)).await;
            }
        });
    }
}
async fn tell(s: &mut Socket, msg: FromHub) -> Result<()> {
    send(s, Frame::text(text(&msg))).await.map_err(|_| Offline)
}
async fn read<T: serde::de::DeserializeOwned>(s: &mut Socket) -> Result<T> {
    match timeout(WAIT, s.next()).await {
        Ok(Some(Ok(Frame::Text(data)))) => serde_json::from_str(&data).map_err(|_| Invalid),
        _ => Err(Offline),
    }
}
async fn catch_up(rooms: &Rooms, id: OrganizationId, s: &mut Socket, seen: &mut u64) -> Result<()> {
    loop {
        let batch = lock(rooms).room(id)?.batch(*seen)?;
        let Some(FromHub::Entries { from, entries }) = batch else {
            return Ok(());
        };
        *seen += entries.len() as u64;
        tell(s, FromHub::Entries { from, entries }).await?;
    }
}
async fn handle(rooms: &Rooms, socket: &mut Option<Socket>) -> Result<()> {
    let s = socket.as_mut().ok_or(Offline)?;
    let nonce = encode(&*random::<32>());
    tell(
        s,
        FromHub::Challenge {
            version: VERSION,
            nonce: nonce.clone(),
        },
    )
    .await?;
    let Introduction {
        organization: id,
        key,
        purpose,
    } = read::<Hello>(s).await?.open(&nonce).ok_or(NotMember)?;
    if let Purpose::Create { token, entry } = purpose {
        lock(rooms).append(id, key, entry, Some(token))?;
        return tell(s, FromHub::Ready).await;
    }
    let (member, _org, _machine) = {
        let mut db = lock(rooms);
        let room = db.room(id)?;
        let member = room.ledger.roster().signer(&key);
        if member.is_none()
            && !(matches!(purpose, Purpose::Write { .. }) && room.ledger.roster().is_invited(&key))
        {
            return Err(NotMember);
        }
        let org = room.slots.clone().try_acquire_owned().map_err(|_| Busy)?;
        let machine = member
            .map(|m| {
                room.machines
                    .entry(m)
                    .or_insert_with(|| Arc::new(Semaphore::new(256)))
                    .clone()
                    .try_acquire_owned()
            })
            .transpose()
            .map_err(|_| Busy)?;
        (member, org, machine)
    };
    match purpose {
        Purpose::Create { .. } => Err(Invalid),
        Purpose::Write { mut seen } => {
            catch_up(rooms, id, s, &mut seen).await?;
            tell(s, FromHub::Ready).await?;
            let entry = read(s).await?;
            lock(rooms).append(id, key, entry, None)?;
            tell(s, FromHub::Ready).await
        }
        Purpose::Stay { seen } => stay(rooms, id, member.ok_or(NotMember)?, s, seen).await,
        Purpose::Dial { to } => {
            let from = member.ok_or(NotMember)?;
            let call = Uuid::new_v4();
            let (tx, rx) = oneshot::channel();
            {
                let mut db = lock(rooms);
                let room = db.room(id)?;
                if !room.ledger.roster().has(to) || from == to {
                    return Err(Offline);
                }
                room.online
                    .get(&to)
                    .ok_or(Offline)?
                    .try_send(FromHub::Call { id: call, from })
                    .map_err(|_| Busy)?;
                room.calls.insert(call, (to, tx));
            }
            let answer = timeout(WAIT, rx).await;
            lock(rooms).room(id)?.calls.remove(&call);
            let mut other = answer.map_err(|_| Offline)?.map_err(|_| Offline)?;
            tell(s, FromHub::Ready).await?;
            relay(rooms, id, from, to, s, &mut other.socket).await
        }
        Purpose::Accept { call } => {
            let tx = {
                let mut db = lock(rooms);
                let room = db.room(id)?;
                if room.calls.get(&call).map(|c| c.0) != member {
                    return Err(Offline);
                }
                room.calls.remove(&call).ok_or(Offline)?.1
            };
            tell(s, FromHub::Ready).await?;
            let (done, closed) = oneshot::channel();
            tx.send(Answer {
                socket: socket.take().ok_or(Offline)?,
                _done: done,
            })
            .map_err(|_| Offline)?;
            let _ = closed.await;
            Ok(())
        }
    }
}
async fn stay(
    rooms: &Rooms,
    id: OrganizationId,
    member: MachineId,
    s: &mut Socket,
    mut seen: u64,
) -> Result<()> {
    let (tx, mut rx) = mpsc::channel(32);
    let mut changed = {
        let mut db = lock(rooms);
        let room = db.room(id)?;
        room.online.insert(member, tx.clone());
        let changed = room.changed.subscribe();
        room.changed.send_replace(());
        changed
    };
    let result=async {
        let mut ping=tokio::time::interval(PING);
        let mut last=Instant::now();
        loop{
            tokio::select!{
                _=changed.changed()=>{
                    catch_up(rooms,id,s,&mut seen).await?;
                    let online={
                        let mut db=lock(rooms);
                        let room=db.room(id)?;
                        if !room.ledger.roster().has(member)||!room.online.get(&member).is_some_and(|t|t.same_channel(&tx)){return Err(NotMember)}
                        room.online.keys().copied().collect()
                    };
                    tell(s,FromHub::Online(online)).await?;
                }
                Some(call)=rx.recv()=>tell(s,call).await?,
                _=ping.tick()=>{
                    if last.elapsed()>IDLE{return Err(Offline)}
                    send(s,Frame::Ping(Default::default())).await.map_err(|_|Offline)?;
                }
                frame=s.next()=>match frame{
                    Some(Ok(Frame::Pong(_)|Frame::Ping(_)))=>last=Instant::now(),
                    _=>return Err(Offline),
                }
            }
        }
    }.await;
    let mut db = lock(rooms);
    let room = db.room(id)?;
    if room
        .online
        .get(&member)
        .is_some_and(|t| t.same_channel(&tx))
    {
        room.online.remove(&member);
        room.changed.send_replace(());
    }
    result
}
async fn relay(
    rooms: &Rooms,
    id: OrganizationId,
    from: MachineId,
    to: MachineId,
    a: &mut Socket,
    b: &mut Socket,
) -> Result<()> {
    let mut changed = lock(rooms).room(id)?.changed.subscribe();
    let mut ping = tokio::time::interval(PING);
    let mut last = [Instant::now(); 2];
    loop {
        {
            let mut db = lock(rooms);
            let r = db.room(id)?.ledger.roster();
            if !r.has(from) || !r.has(to) {
                return Err(NotMember);
            }
        }
        let (frame, index) = tokio::select! {
            _=changed.changed()=>continue,
            _=ping.tick()=>{
                if last.iter().any(|at|at.elapsed()>IDLE){return Err(Offline)}
                for socket in [&mut *a,&mut *b]{send(socket,Frame::Ping(Default::default())).await.map_err(|_|Offline)?}
                continue
            }
            frame=a.next()=>(frame,0),
            frame=b.next()=>(frame,1),
        };
        last[index] = Instant::now();
        match frame {
            Some(Ok(Frame::Binary(data))) => {
                let (sender, dest) = if index == 0 {
                    (from, &mut *b)
                } else {
                    (to, &mut *a)
                };
                let until = lock(rooms).room(id)?.delay(sender, data.len());
                tokio::time::sleep_until(until).await;
                send(dest, Frame::Binary(data)).await.map_err(|_| Offline)?;
            }
            Some(Ok(Frame::Ping(_) | Frame::Pong(_))) => {}
            _ => return Ok(()),
        }
    }
}

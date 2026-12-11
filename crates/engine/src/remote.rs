use crate::EngineHandle;
use crate::live::{self, LiveOptions};
use eyre::{Context as _, Result, bail, eyre};
use hl_core::{EngineCommand, EngineEvent, NodeId, Notice, NoticeLevel};
use hl_transport::{Transport, open_transport, ssh_command, ssh_remote_address};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, broadcast, mpsc};
use uuid::Uuid;

pub const REMOTE_ENGINE_PROTOCOL: u16 = 2;
pub const MAX_REMOTE_FRAME: usize = 96 * 1024 * 1024;
pub const DEFAULT_REMOTE_ENGINE_PORT: u16 = 7412;
const FRAME_COMPRESSED_LZ4: u32 = 1 << 31;
const FRAME_COMPRESSED_ZSTD: u32 = 1 << 30;
const FRAME_FLAGS: u32 = FRAME_COMPRESSED_LZ4 | FRAME_COMPRESSED_ZSTD;
const COMPRESSION_THRESHOLD: usize = 256;
const ZSTD_COMPRESSION_THRESHOLD: usize = 4096;
const JOURNAL_EVENT_LIMIT: usize = 4096;
const JOURNAL_BYTE_LIMIT: usize = 32 * 1024 * 1024;
const JOURNAL_COMPACT_BYTES: u64 = (JOURNAL_BYTE_LIMIT * 2) as u64;
const JOURNAL_MAGIC: &[u8; 8] = b"HLENJRN1";
const JOURNAL_WRITE_BATCH_BYTES: usize = 64 * 1024;
const CLIENT_QUEUE: usize = 4096;
const CLIENT_QUEUE_BYTES: usize = 32 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(4);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineClientFrame {
    Hello {
        token: String,
        protocol: u16,
        client: String,
        client_id: String,
        after_seq: Option<u64>,
    },
    Command {
        id: u64,
        command: EngineCommand,
    },
    Stop,
}

#[derive(Serialize)]
enum EngineClientFrameRef<'a> {
    #[allow(dead_code)]
    Hello {
        token: &'a str,
        protocol: u16,
        client: &'a str,
        client_id: &'a str,
        after_seq: Option<u64>,
    },
    Command {
        id: u64,
        command: &'a EngineCommand,
    },
    #[allow(dead_code)]
    Stop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineServerFrame {
    HelloOk {
        protocol: u16,
        node: NodeId,
        node_name: String,
        latest_seq: u64,
    },
    Event {
        seq: u64,
        event: EngineEvent,
    },
    Error {
        message: String,
    },
    Ping,
    CommandAck {
        id: u64,
    },
}

#[derive(Serialize)]
enum EngineServerFrameRef<'a> {
    #[allow(dead_code)]
    HelloOk {
        protocol: u16,
        node: NodeId,
        node_name: &'a str,
        latest_seq: u64,
    },
    Event {
        seq: u64,
        event: &'a EngineEvent,
    },
    #[allow(dead_code)]
    Error {
        message: &'a str,
    },
    #[allow(dead_code)]
    Ping,
    #[allow(dead_code)]
    CommandAck {
        id: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenOptions {
    pub host: IpAddr,
    pub port: u16,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            host: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port: DEFAULT_REMOTE_ENGINE_PORT,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DaemonFile {
    pub pid: u32,
    pub endpoint: String,
    pub token: String,
    pub node: NodeId,
    pub node_name: String,
    pub protocol: u16,
    pub version: String,
    pub started: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonPeer {
    pub name: String,
    pub endpoint: String,
    pub token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DaemonIdentity {
    node: NodeId,
    token: String,
}

pub fn daemon_file(root: &Path) -> PathBuf {
    root.join("daemon.json")
}

pub fn daemon_log(root: &Path) -> PathBuf {
    root.join("daemon.log")
}

pub fn daemon_peers_file(root: &Path) -> PathBuf {
    root.join("peers.json")
}

fn read_daemon_peers_result(root: &Path) -> Result<Vec<DaemonPeer>> {
    let path = daemon_peers_file(root);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn read_daemon_peers(root: &Path) -> Vec<DaemonPeer> {
    read_daemon_peers_result(root).unwrap_or_default()
}

pub fn write_daemon_peers(root: &Path, peers: &[DaemonPeer]) -> Result<()> {
    write_json_private(&daemon_peers_file(root), &peers)
}

pub fn read_daemon_file(root: &Path) -> Option<DaemonFile> {
    serde_json::from_slice(&std::fs::read(daemon_file(root)).ok()?).ok()
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    std::io::Write::write_all(&mut options.open(path)?, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn write_json_private(path: &Path, value: &impl Serialize) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    write_private(&tmp, &serde_json::to_vec_pretty(value)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn load_or_create_identity(root: &Path) -> Result<DaemonIdentity> {
    let path = root.join("identity.json");
    if let Ok(bytes) = std::fs::read(&path)
        && let Ok(identity) = serde_json::from_slice::<DaemonIdentity>(&bytes)
    {
        return Ok(identity);
    }
    let identity = DaemonIdentity {
        node: NodeId::random(),
        token: Uuid::new_v4().to_string(),
    };
    write_json_private(&path, &identity)?;
    Ok(identity)
}

fn encode_frame(frame: &impl Serialize) -> bincode::Result<Vec<u8>> {
    let payload = bincode::serialize(frame)?;
    if payload.len() > MAX_REMOTE_FRAME {
        return Err(Box::new(bincode::ErrorKind::SizeLimit));
    }
    let compressed = if payload.len() >= ZSTD_COMPRESSION_THRESHOLD {
        zstd::bulk::compress(&payload, 1)
            .ok()
            .and_then(|compressed| {
                (compressed.len() + 4 < payload.len() * 9 / 10).then(|| {
                    let mut body = Vec::with_capacity(4 + compressed.len());
                    body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                    body.extend_from_slice(&compressed);
                    (body, FRAME_COMPRESSED_ZSTD)
                })
            })
    } else if payload.len() >= COMPRESSION_THRESHOLD {
        let compressed = lz4_flex::block::compress_prepend_size(&payload);
        (compressed.len() < payload.len() * 9 / 10).then_some((compressed, FRAME_COMPRESSED_LZ4))
    } else {
        None
    };
    let (body, flags) = compressed.unwrap_or((payload, 0));
    if body.len() > MAX_REMOTE_FRAME {
        return Err(Box::new(bincode::ErrorKind::SizeLimit));
    }
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&(flags | body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

async fn write_frame<W>(writer: &mut W, frame: &impl Serialize) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    let bytes = encode_frame(frame)?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_frame<R>(reader: &mut R) -> Result<Option<Vec<u8>>>
where
    R: AsyncRead + Unpin,
{
    let mut length = [0_u8; 4];
    if let Err(error) = reader.read_exact(&mut length).await {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            return Ok(None);
        }
        return Err(error.into());
    }
    let header = u32::from_le_bytes(length);
    let compression = header & FRAME_FLAGS;
    let length = (header & !FRAME_FLAGS) as usize;
    if length > MAX_REMOTE_FRAME {
        bail!("remote engine frame is too large");
    }
    let mut payload = vec![0_u8; length];
    reader.read_exact(&mut payload).await?;
    match compression {
        0 => {}
        FRAME_COMPRESSED_LZ4 => {
            payload = lz4_flex::block::decompress_size_prepended(&payload)?;
            if payload.len() > MAX_REMOTE_FRAME {
                bail!("decompressed remote engine frame is too large");
            }
        }
        FRAME_COMPRESSED_ZSTD => {
            if payload.len() < 4 {
                bail!("compressed remote engine frame is truncated");
            }
            let decompressed_len = u32::from_le_bytes(payload[..4].try_into()?) as usize;
            if decompressed_len > MAX_REMOTE_FRAME {
                bail!("decompressed remote engine frame is too large");
            }
            payload = zstd::bulk::decompress(&payload[4..], decompressed_len)?;
        }
        _ => bail!("remote engine frame uses an unknown compression format"),
    }
    Ok(Some(payload))
}

fn decode_frame<T>(payload: &[u8]) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    Ok(bincode::deserialize(payload)?)
}

struct JournalEntry {
    seq: u64,
    frame: Arc<Vec<u8>>,
}

struct JournalStorage {
    path: PathBuf,
    file: std::fs::File,
    len: u64,
    pending: Vec<u8>,
}

impl JournalStorage {
    fn open_file(path: &Path) -> std::io::Result<(std::fs::File, u64)> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        let len = file.metadata()?.len();
        Ok((file, len))
    }

    fn open(path: &Path) -> std::io::Result<Self> {
        let (file, len) = Self::open_file(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            len,
            file,
            pending: Vec::new(),
        })
    }

    fn write_header(&mut self) -> std::io::Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(JOURNAL_MAGIC)?;
        self.len = JOURNAL_MAGIC.len() as u64;
        self.pending.clear();
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&self.pending)?;
        self.pending.clear();
        Ok(())
    }

    fn clear(&mut self) -> std::io::Result<()> {
        self.flush()?;
        self.write_header()
    }

    fn append(&mut self, seq: u64, frame: &[u8]) -> std::io::Result<()> {
        self.pending.extend_from_slice(&seq.to_le_bytes());
        self.pending
            .extend_from_slice(&(frame.len() as u32).to_le_bytes());
        self.pending.extend_from_slice(frame);
        self.len += 8 + 4 + frame.len() as u64;
        if self.pending.len() >= JOURNAL_WRITE_BATCH_BYTES {
            self.flush()?;
        }
        Ok(())
    }

    fn compact(&mut self, entries: &[Arc<JournalEntry>]) -> std::io::Result<()> {
        self.flush()?;
        let tmp = self.path.with_extension("journal.tmp");
        {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let mut tmp_file = options.open(&tmp)?;
            tmp_file.write_all(JOURNAL_MAGIC)?;
            for entry in entries {
                tmp_file.write_all(&entry.seq.to_le_bytes())?;
                tmp_file.write_all(&(entry.frame.len() as u32).to_le_bytes())?;
                tmp_file.write_all(&entry.frame)?;
            }
            tmp_file.sync_all()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, &self.path)?;
        let (file, _) = Self::open_file(&self.path)?;
        self.file = file;
        self.len = JOURNAL_MAGIC.len() as u64
            + entries
                .iter()
                .map(|entry| 8 + 4 + entry.frame.len() as u64)
                .sum::<u64>();
        Ok(())
    }
}

impl Drop for JournalStorage {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[derive(Default)]
struct Journal {
    entries: VecDeque<Arc<JournalEntry>>,
    bytes: usize,
    storage: Option<JournalStorage>,
}

impl Journal {
    fn load(path: &Path) -> Result<Self> {
        let mut storage = JournalStorage::open(path)?;
        if storage.len == 0 {
            storage.write_header()?;
        }
        let mut journal = Journal {
            entries: VecDeque::new(),
            bytes: 0,
            storage: None,
        };
        let mut magic = [0_u8; 8];
        storage.file.seek(SeekFrom::Start(0))?;
        if storage.file.read_exact(&mut magic).is_err() || magic != *JOURNAL_MAGIC {
            storage.write_header()?;
        }
        let mut valid_len = JOURNAL_MAGIC.len() as u64;
        let mut last_seq = 0;
        loop {
            let mut header = [0_u8; 12];
            if let Err(error) = storage.file.read_exact(&mut header) {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }
            let seq = u64::from_le_bytes(header[..8].try_into()?);
            let len = u32::from_le_bytes(header[8..].try_into()?) as usize;
            if !(5..=MAX_REMOTE_FRAME + 4).contains(&len) || seq <= last_seq {
                break;
            }
            let mut frame = vec![0_u8; len];
            if let Err(error) = storage.file.read_exact(&mut frame) {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }
            last_seq = seq;
            journal.push_in_memory(
                Arc::new(JournalEntry {
                    seq,
                    frame: Arc::new(frame),
                }),
                false,
            );
            valid_len = storage.file.stream_position()?;
        }
        if valid_len != storage.len {
            storage.file.set_len(valid_len)?;
            storage.len = valid_len;
        }
        journal.storage = Some(storage);
        if journal
            .storage
            .as_ref()
            .is_some_and(|storage| storage.len > JOURNAL_COMPACT_BYTES)
        {
            let entries: Vec<_> = journal.entries.iter().cloned().collect();
            if let Some(storage) = &mut journal.storage {
                storage.compact(&entries)?;
            }
        }
        Ok(journal)
    }

    fn push_in_memory(&mut self, entry: Arc<JournalEntry>, replaces_state: bool) {
        if replaces_state {
            self.entries.clear();
            self.bytes = 0;
        }
        self.bytes += entry.frame.len();
        self.entries.push_back(entry);
        while self.entries.len() > JOURNAL_EVENT_LIMIT
            || (self.bytes > JOURNAL_BYTE_LIMIT && self.entries.len() > 1)
        {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes = self.bytes.saturating_sub(entry.frame.len());
            }
        }
    }

    fn push(&mut self, entry: Arc<JournalEntry>, replaces_state: bool) -> Result<()> {
        if replaces_state && let Some(storage) = &mut self.storage {
            storage.clear()?;
        }
        if let Some(storage) = &mut self.storage {
            storage.append(entry.seq, &entry.frame)?;
        }
        self.push_in_memory(entry, replaces_state);
        if self
            .storage
            .as_ref()
            .is_some_and(|storage| storage.len > JOURNAL_COMPACT_BYTES)
        {
            let entries: Vec<_> = self.entries.iter().cloned().collect();
            if let Some(storage) = &mut self.storage {
                storage.compact(&entries)?;
            }
        }
        Ok(())
    }

    fn get(&self, seq: u64) -> Option<Arc<JournalEntry>> {
        let (front, back) = self.entries.as_slices();
        front
            .binary_search_by_key(&seq, |entry| entry.seq)
            .ok()
            .and_then(|index| front.get(index))
            .or_else(|| {
                back.binary_search_by_key(&seq, |entry| entry.seq)
                    .ok()
                    .and_then(|index| back.get(index))
            })
            .cloned()
    }

    fn replay(&self, after_seq: Option<u64>) -> Vec<Arc<JournalEntry>> {
        let Some(after_seq) = after_seq else {
            return self.entries.iter().cloned().collect();
        };
        let contiguous = self
            .entries
            .front()
            .is_some_and(|first| first.seq <= after_seq.saturating_add(1));
        if !contiguous {
            return self.entries.iter().cloned().collect();
        }
        self.entries
            .iter()
            .filter(|entry| entry.seq > after_seq)
            .cloned()
            .collect()
    }

    fn latest_seq(&self) -> u64 {
        self.entries.back().map_or(0, |entry| entry.seq)
    }
}

struct Hub {
    token: String,
    node: NodeId,
    node_name: String,
    next_seq: AtomicU64,
    journal: RwLock<Journal>,
    broadcast: broadcast::Sender<u64>,
    commands: mpsc::UnboundedSender<EngineCommand>,
    processed_commands: RwLock<HashMap<String, u64>>,
    shutdown: Notify,
    stopped: AtomicBool,
}

impl Hub {
    fn append_event(&self, seq: u64, event: &EngineEvent) -> Result<()> {
        let frame = Arc::new(encode_frame(&EngineServerFrameRef::Event { seq, event })?);
        let entry = Arc::new(JournalEntry { seq, frame });
        self.journal
            .write()
            .unwrap()
            .push(entry, matches!(event, EngineEvent::Snapshot(_)))?;
        let _ = self.broadcast.send(seq);
        Ok(())
    }

    fn replay(&self, after_seq: Option<u64>) -> (u64, Vec<Arc<JournalEntry>>) {
        let journal = self.journal.read().unwrap();
        (journal.latest_seq(), journal.replay(after_seq))
    }
}

pub async fn serve_remote_engine(
    listener: TcpListener,
    token: String,
    node: NodeId,
    node_name: String,
    engine: EngineHandle,
) -> Result<()> {
    serve_remote_engine_inner(listener, token, node, node_name, engine, None, Vec::new()).await
}

async fn serve_remote_engine_inner(
    listener: TcpListener,
    token: String,
    node: NodeId,
    node_name: String,
    engine: EngineHandle,
    journal_path: Option<PathBuf>,
    peers: Vec<DaemonPeer>,
) -> Result<()> {
    let peers_root = journal_path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let journal = if let Some(path) = journal_path {
        Journal::load(&path)?
    } else {
        Journal::default()
    };
    let next_seq = journal.latest_seq().saturating_add(1).max(1);
    let (broadcast, _) = broadcast::channel(CLIENT_QUEUE);
    let hub = Arc::new(Hub {
        token,
        node,
        node_name,
        next_seq: AtomicU64::new(next_seq),
        journal: RwLock::new(journal),
        broadcast,
        commands: engine.commands.clone(),
        processed_commands: RwLock::new(HashMap::new()),
        shutdown: Notify::new(),
        stopped: AtomicBool::new(false),
    });
    let forward_hub = Arc::clone(&hub);
    tokio::spawn(async move {
        let mut events = engine.events;
        while let Some(event) = events.recv().await {
            let seq = forward_hub.next_seq.fetch_add(1, Ordering::Relaxed);
            if let Err(error) = forward_hub.append_event(seq, &event) {
                eprintln!("could not encode remote engine event: {error}");
            }
        }
    });
    spawn_peer_manager(&hub, peers, peers_root.as_deref());
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let hub = Arc::clone(&hub);
                tokio::spawn(async move {
                    if let Err(error) = handle_client(stream, hub).await {
                        eprintln!("remote engine client error: {error}");
                    }
                });
            }
            () = hub.shutdown.notified() => {
                break;
            }
        }
    }
    hub.stopped.store(true, Ordering::Relaxed);
    hub.shutdown.notify_waiters();
    Ok(())
}

fn append_hub_event(hub: &Hub, event: EngineEvent) {
    let seq = hub.next_seq.fetch_add(1, Ordering::Relaxed);
    if let Err(error) = hub.append_event(seq, &event) {
        eprintln!("could not encode remote engine peer event: {error}");
    }
}

fn spawn_peer_watcher(hub: Arc<Hub>, peer: DaemonPeer) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut current: Option<(NodeId, String, bool)> = None;
        loop {
            if hub.stopped.load(Ordering::Relaxed) {
                return;
            }
            match ping_remote(&peer.endpoint, &peer.token).await {
                Ok(EngineServerFrame::HelloOk {
                    node, node_name, ..
                }) => {
                    let changed = current
                        .as_ref()
                        .is_none_or(|(old_node, old_name, connected)| {
                            *old_node != node || old_name != &node_name || !connected
                        });
                    if changed {
                        append_hub_event(
                            &hub,
                            EngineEvent::PeerNode {
                                node,
                                name: node_name.clone(),
                                connected: true,
                            },
                        );
                    }
                    current = Some((node, node_name, true));
                }
                Ok(_) | Err(_) => {
                    if let Some((node, name, connected)) = &mut current
                        && *connected
                    {
                        append_hub_event(
                            &hub,
                            EngineEvent::PeerNode {
                                node: *node,
                                name: name.clone(),
                                connected: false,
                            },
                        );
                        *connected = false;
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(10)) => {}
                () = hub.shutdown.notified() => return,
            }
        }
    })
}

fn spawn_peer_manager(hub: &Arc<Hub>, initial: Vec<DaemonPeer>, root: Option<&Path>) {
    let Some(root) = root.map(Path::to_path_buf) else {
        for peer in initial {
            spawn_peer_watcher(Arc::clone(hub), peer);
        }
        return;
    };
    let hub = Arc::clone(hub);
    tokio::spawn(async move {
        let mut watchers = HashMap::<String, (DaemonPeer, tokio::task::JoinHandle<()>)>::new();
        for peer in initial {
            let handle = spawn_peer_watcher(Arc::clone(&hub), peer.clone());
            watchers.insert(peer.name.clone(), (peer, handle));
        }
        loop {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(2)) => {}
                () = hub.shutdown.notified() => return,
            }
            if hub.stopped.load(Ordering::Relaxed) {
                return;
            }
            let Ok(peers) = read_daemon_peers_result(&root) else {
                continue;
            };
            let desired: HashMap<String, DaemonPeer> = peers
                .into_iter()
                .map(|peer| (peer.name.clone(), peer))
                .collect();
            watchers.retain(|name, (_, handle)| {
                let keep = desired.contains_key(name);
                if !keep {
                    handle.abort();
                }
                keep
            });
            for (name, peer) in desired {
                if watchers
                    .get(&name)
                    .is_some_and(|(current, _)| current == &peer)
                {
                    continue;
                }
                if let Some((_, handle)) = watchers.remove(&name) {
                    handle.abort();
                }
                let handle = spawn_peer_watcher(Arc::clone(&hub), peer.clone());
                watchers.insert(name, (peer, handle));
            }
        }
    });
}

fn token_matches(given: &str, expected: &str) -> bool {
    let given = sha2::Sha256::digest(given.as_bytes());
    let expected = sha2::Sha256::digest(expected.as_bytes());
    given
        .iter()
        .zip(expected.iter())
        .fold(0_u8, |different, (a, b)| different | (a ^ b))
        == 0
}

async fn handle_client(stream: TcpStream, hub: Arc<Hub>) -> Result<()> {
    stream.set_nodelay(true)?;
    let (mut reader, mut writer) = stream.into_split();
    let Some(payload) = tokio::time::timeout(CONNECT_TIMEOUT, read_frame(&mut reader)).await??
    else {
        bail!("remote engine client closed during handshake");
    };
    let hello: EngineClientFrame = decode_frame(&payload)?;
    let EngineClientFrame::Hello {
        token,
        protocol,
        client: _,
        client_id,
        after_seq,
    } = hello
    else {
        bail!("remote engine client did not start with a handshake");
    };
    if !token_matches(&token, &hub.token) {
        write_frame(
            &mut writer,
            &EngineServerFrame::Error {
                message: "remote engine authentication failed".into(),
            },
        )
        .await?;
        bail!("remote engine authentication failed");
    }
    if protocol != REMOTE_ENGINE_PROTOCOL {
        write_frame(
            &mut writer,
            &EngineServerFrame::Error {
                message: format!(
                    "remote engine protocol {protocol} is not supported by protocol {REMOTE_ENGINE_PROTOCOL}"
                ),
            },
        )
        .await?;
        bail!("unsupported remote engine protocol");
    }

    let subscription = hub.broadcast.subscribe();
    let (latest_seq, replay) = hub.replay(after_seq);
    let (control_sender, control_receiver) = mpsc::unbounded_channel();
    let (write_sender, write_receiver) = frame_queue(CLIENT_QUEUE_BYTES);
    tokio::spawn(async move {
        if let Err(error) = write_wire_frames(writer, write_receiver).await {
            eprintln!("remote engine socket writer error: {error}");
        }
    });
    let write_hub = Arc::clone(&hub);
    tokio::spawn(async move {
        if let Err(error) = write_client(
            write_sender,
            write_hub,
            latest_seq,
            replay,
            subscription,
            control_receiver,
        )
        .await
        {
            eprintln!("remote engine writer error: {error}");
        }
    });

    loop {
        let Some(payload) = read_frame(&mut reader).await? else {
            return Ok(());
        };
        match decode_frame::<EngineClientFrame>(&payload)? {
            EngineClientFrame::Command { id, command } => {
                if matches!(command, EngineCommand::Shutdown) || id == 0 {
                    continue;
                }
                let duplicate = {
                    let mut processed = hub.processed_commands.write().unwrap();
                    let latest = processed.get(&client_id).copied().unwrap_or(0);
                    if id <= latest {
                        true
                    } else {
                        if processed.len() >= 65_536
                            && !processed.contains_key(&client_id)
                            && let Some(oldest) = processed.keys().next().cloned()
                        {
                            processed.remove(&oldest);
                        }
                        processed.insert(client_id.clone(), id);
                        false
                    }
                };
                if !duplicate && hub.commands.send(command).is_err() {
                    return Ok(());
                }
                let _ = control_sender.send(id);
            }
            EngineClientFrame::Stop => {
                hub.stopped.store(true, Ordering::Relaxed);
                hub.shutdown.notify_waiters();
                return Ok(());
            }
            EngineClientFrame::Hello { .. } => {}
        }
    }
}

struct QueuedFrame {
    bytes: Arc<Vec<u8>>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

struct FrameQueueSender {
    frames: mpsc::UnboundedSender<QueuedFrame>,
    permits: Arc<Semaphore>,
    capacity: usize,
}

impl FrameQueueSender {
    async fn send_wait(&self, frame: Arc<Vec<u8>>) -> Result<()> {
        let permit = self
            .permits
            .clone()
            .acquire_many_owned(frame.len().min(self.capacity) as u32)
            .await
            .map_err(|_| eyre!("remote engine socket writer closed"))?;
        self.frames
            .send(QueuedFrame {
                bytes: frame,
                _permit: permit,
            })
            .map_err(|_| eyre!("remote engine socket writer closed"))
    }

    fn send(&self, frame: Arc<Vec<u8>>) -> Result<()> {
        let permit = self
            .permits
            .clone()
            .try_acquire_many_owned(frame.len().min(self.capacity) as u32)
            .map_err(|_| eyre!("remote engine client is consuming events too slowly"))?;
        self.frames
            .send(QueuedFrame {
                bytes: frame,
                _permit: permit,
            })
            .map_err(|_| eyre!("remote engine socket writer closed"))
    }
}

fn frame_queue(capacity: usize) -> (FrameQueueSender, mpsc::UnboundedReceiver<QueuedFrame>) {
    let (frames, receiver) = mpsc::unbounded_channel();
    (
        FrameQueueSender {
            frames,
            permits: Arc::new(Semaphore::new(capacity)),
            capacity,
        },
        receiver,
    )
}

async fn write_wire_frames(
    mut writer: OwnedWriteHalf,
    mut frames: mpsc::UnboundedReceiver<QueuedFrame>,
) -> Result<()> {
    while let Some(first) = frames.recv().await {
        let mut held = Vec::with_capacity(64);
        held.push(first);
        while held.len() < 64 {
            match frames.try_recv() {
                Ok(frame) => held.push(frame),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
        let mut frame_index = 0;
        let mut frame_offset = 0;
        while frame_index < held.len() {
            let mut slices = Vec::with_capacity(held.len() - frame_index);
            slices.push(std::io::IoSlice::new(
                &held[frame_index].bytes[frame_offset..],
            ));
            slices.extend(
                held[frame_index + 1..]
                    .iter()
                    .map(|frame| std::io::IoSlice::new(&frame.bytes)),
            );
            let written = writer.write_vectored(&slices).await?;
            if written == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "remote engine socket accepted zero bytes",
                )
                .into());
            }
            frame_offset += written;
            while frame_index < held.len() && frame_offset >= held[frame_index].bytes.len() {
                frame_offset -= held[frame_index].bytes.len();
                frame_index += 1;
            }
        }
        writer.flush().await?;
        drop(held);
    }
    Ok(())
}

fn queue_encoded_frame(sender: &FrameQueueSender, frame: &Arc<Vec<u8>>) -> Result<()> {
    sender.send(Arc::clone(frame))
}

fn queue_frame(sender: &FrameQueueSender, frame: &impl Serialize) -> Result<()> {
    queue_encoded_frame(sender, &Arc::new(encode_frame(frame)?))
}

async fn write_client(
    writer: FrameQueueSender,
    hub: Arc<Hub>,
    latest_seq: u64,
    replay: Vec<Arc<JournalEntry>>,
    mut subscription: broadcast::Receiver<u64>,
    mut control: mpsc::UnboundedReceiver<u64>,
) -> Result<()> {
    queue_frame(
        &writer,
        &EngineServerFrame::HelloOk {
            protocol: REMOTE_ENGINE_PROTOCOL,
            node: hub.node,
            node_name: hub.node_name.clone(),
            latest_seq,
        },
    )?;
    let mut written = 0;
    for entry in replay {
        written = written.max(entry.seq);
        writer.send_wait(Arc::clone(&entry.frame)).await?;
    }
    let ping = Arc::new(encode_frame(&EngineServerFrame::Ping)?);
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            ack = control.recv() => {
                let Some(id) = ack else {
                    return Ok(());
                };
                queue_frame(&writer, &EngineServerFrame::CommandAck { id })?;
            }
            entry = subscription.recv() => {
                match entry {
                    Ok(seq) => {
                        if seq <= written {
                            continue;
                        }
                        let entry = hub
                            .journal
                            .read()
                            .unwrap()
                            .get(seq)
                            .ok_or_else(|| eyre!("remote engine event expired before delivery"))?;
                        written = written.max(seq);
                        queue_encoded_frame(&writer, &entry.frame)?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => return Ok(()),
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
            _ = heartbeat.tick() => {
                queue_encoded_frame(&writer, &ping)?;
            }
        }
    }
}

pub async fn run_daemon(
    root: PathBuf,
    listen: ListenOptions,
    live_options: LiveOptions,
    node_name: Option<String>,
) -> Result<()> {
    std::fs::create_dir_all(&root)
        .with_context(|| format!("could not create {}", root.display()))?;
    let listener = TcpListener::bind((listen.host, listen.port)).await?;
    let endpoint = format!("tcp://{}", listener.local_addr()?);
    let identity = load_or_create_identity(&root)?;
    let node_name = node_name.unwrap_or_else(|| {
        std::env::var_os("HOSTNAME")
            .or_else(|| std::env::var_os("COMPUTERNAME"))
            .and_then(|name| name.into_string().ok())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "hyperlattice-node".into())
    });
    let file = DaemonFile {
        pid: std::process::id(),
        endpoint: endpoint.clone(),
        token: identity.token.clone(),
        node: identity.node,
        node_name: node_name.clone(),
        protocol: REMOTE_ENGINE_PROTOCOL,
        version: env!("CARGO_PKG_VERSION").into(),
        started: chrono::Utc::now(),
    };
    write_json_private(&daemon_file(&root), &file)?;
    let engine = live::spawn(live_options);
    let result = serve_remote_engine_inner(
        listener,
        identity.token,
        identity.node,
        node_name,
        engine,
        Some(root.join("events.journal")),
        read_daemon_peers(&root),
    )
    .await;
    let _ = std::fs::remove_file(daemon_file(&root));
    result
}

fn default_ssh_remote() -> String {
    format!("127.0.0.1:{DEFAULT_REMOTE_ENGINE_PORT}")
}

fn configure_ssh_stdio(command: &mut tokio::process::Command) {
    command
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
}

pub async fn discover_ssh_token(endpoint: &str) -> Result<String> {
    let mut command = ssh_command(endpoint, &default_ssh_remote())?;
    command.arg(
        "hyp=$(command -v hyperlattice 2>/dev/null || printf '%s' \"$HOME/.local/bin/hyperlattice\"); \
         if [ -x \"$hyp\" ]; then \"$hyp\" daemon connect-info --json 2>/dev/null && exit 0; fi; \
         if [ -n \"$XDG_DATA_HOME\" ]; then cat \"$XDG_DATA_HOME/hyperlattice/daemon/daemon.json\" 2>/dev/null; \
         else cat \"$HOME/.local/share/hyperlattice/daemon/daemon.json\" 2>/dev/null; fi",
    );
    configure_ssh_stdio(&mut command);
    command.stdout(std::process::Stdio::piped());
    let output = tokio::time::timeout(CONNECT_TIMEOUT, command.output()).await??;
    if !output.status.success() {
        bail!("could not discover the remote Hyperlattice daemon token");
    }
    let file: DaemonFile = serde_json::from_slice(&output.stdout)?;
    Ok(file.token)
}

async fn start_ssh_daemon(endpoint: &str) -> Result<()> {
    let mut command = ssh_command(endpoint, &default_ssh_remote())?;
    let remote = ssh_remote_address(endpoint, &default_ssh_remote())?;
    let port = remote
        .rsplit_once(':')
        .map(|(_, port)| port)
        .unwrap_or("7412");
    command.arg(format!(
        "hyp=$(command -v hyperlattice 2>/dev/null || printf '%s' \"$HOME/.local/bin/hyperlattice\"); \
         \"$hyp\" daemon start --host 127.0.0.1 --port {port} >/dev/null 2>&1"
    ));
    configure_ssh_stdio(&mut command);
    let status = tokio::time::timeout(Duration::from_secs(12), command.status()).await??;
    if !status.success() {
        bail!("could not start the remote Hyperlattice daemon over SSH");
    }
    Ok(())
}

pub async fn ensure_ssh_daemon(endpoint: &str) -> Result<String> {
    if let Ok(token) = discover_ssh_token(endpoint).await
        && ping_remote(endpoint, &token).await.is_ok()
    {
        return Ok(token);
    }
    start_ssh_daemon(endpoint).await?;
    for _ in 0..30 {
        if let Ok(token) = discover_ssh_token(endpoint).await
            && ping_remote(endpoint, &token).await.is_ok()
        {
            return Ok(token);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("remote Hyperlattice daemon started but its token was not readable")
}

async fn connect_and_hello(
    endpoint: &str,
    token: &str,
    client: &str,
    client_id: &str,
    after_seq: Option<u64>,
) -> Result<(Transport, EngineServerFrame)> {
    let default_remote = default_ssh_remote();
    let mut stream =
        tokio::time::timeout(CONNECT_TIMEOUT, open_transport(endpoint, &default_remote)).await??;
    write_frame(
        &mut stream,
        &EngineClientFrame::Hello {
            token: token.to_owned(),
            protocol: REMOTE_ENGINE_PROTOCOL,
            client: client.to_owned(),
            client_id: client_id.to_owned(),
            after_seq,
        },
    )
    .await?;
    let payload = tokio::time::timeout(CONNECT_TIMEOUT, read_frame(&mut stream))
        .await??
        .ok_or_else(|| eyre!("remote engine closed during handshake"))?;
    let frame = decode_frame::<EngineServerFrame>(&payload)?;
    match frame {
        EngineServerFrame::HelloOk { .. } => Ok((stream, frame)),
        EngineServerFrame::Error { message } => bail!(message),
        EngineServerFrame::Event { .. }
        | EngineServerFrame::Ping
        | EngineServerFrame::CommandAck { .. } => {
            bail!("remote engine sent an event before handshake")
        }
    }
}

pub async fn ping_remote(endpoint: &str, token: &str) -> Result<EngineServerFrame> {
    let (_, hello) = connect_and_hello(
        endpoint,
        token,
        "hyperlattice-cli",
        "hyperlattice-cli",
        None,
    )
    .await?;
    Ok(hello)
}

pub async fn stop_remote(endpoint: &str, token: &str) -> Result<()> {
    let (mut stream, _) = connect_and_hello(
        endpoint,
        token,
        "hyperlattice-cli",
        "hyperlattice-cli",
        None,
    )
    .await?;
    write_frame(&mut stream, &EngineClientFrame::Stop).await
}

#[derive(Clone, Debug)]
pub struct RemoteClientOptions {
    pub endpoint: String,
    pub token: String,
    pub client: String,
}

enum ConnectionMessage {
    Frame(EngineServerFrame),
    Disconnected,
}

pub fn connect_remote(options: RemoteClientOptions) -> EngineHandle {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (outbox, events) = mpsc::unbounded_channel();
    tokio::spawn(remote_client_loop(options, inbox, outbox));
    EngineHandle { commands, events }
}

async fn read_connection(
    mut reader: Box<dyn AsyncRead + Unpin + Send>,
    sender: mpsc::UnboundedSender<ConnectionMessage>,
) {
    loop {
        let frame = tokio::time::timeout(HEARTBEAT_TIMEOUT, read_frame(&mut reader)).await;
        let message = match frame.unwrap_or(Ok(None)) {
            Ok(Some(payload)) => match decode_frame::<EngineServerFrame>(&payload) {
                Ok(frame) => ConnectionMessage::Frame(frame),
                Err(_) => ConnectionMessage::Disconnected,
            },
            Ok(None) | Err(_) => ConnectionMessage::Disconnected,
        };
        let disconnected = matches!(message, ConnectionMessage::Disconnected);
        if sender.send(message).is_err() || disconnected {
            return;
        }
    }
}

fn notice(events: &mpsc::UnboundedSender<EngineEvent>, level: NoticeLevel, text: String) {
    let _ = events.send(EngineEvent::Notice(Notice { level, text }));
}

async fn remote_client_loop(
    options: RemoteClientOptions,
    mut inbox: mpsc::UnboundedReceiver<EngineCommand>,
    events: mpsc::UnboundedSender<EngineEvent>,
) {
    let client_id = Uuid::new_v4().to_string();
    let mut after_seq = None::<u64>;
    let mut next_command_id = 1_u64;
    let mut unacked = BTreeMap::new();
    let mut backoff = Duration::from_millis(200);
    let mut was_connected = false;
    loop {
        let connected = connect_and_hello(
            &options.endpoint,
            &options.token,
            &options.client,
            &client_id,
            after_seq,
        )
        .await;
        let (stream, hello) = match connected {
            Ok(connected) => connected,
            Err(error) => {
                if was_connected || backoff == Duration::from_millis(200) {
                    notice(
                        &events,
                        NoticeLevel::Warning,
                        format!(
                            "Could not connect to remote Hyperlattice daemon {}: {error}",
                            options.endpoint
                        ),
                    );
                }
                was_connected = false;
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };
        backoff = Duration::from_millis(200);
        let (node, node_name) = match hello {
            EngineServerFrame::HelloOk {
                node_name, node, ..
            } => {
                let _ = events.send(EngineEvent::RemoteNode {
                    node,
                    name: node_name.clone(),
                    connected: true,
                });
                if was_connected {
                    notice(
                        &events,
                        NoticeLevel::Success,
                        format!("Reconnected to remote Hyperlattice node {node_name}"),
                    );
                } else {
                    notice(
                        &events,
                        NoticeLevel::Info,
                        format!("Connected to remote Hyperlattice node {node_name} ({node})"),
                    );
                }
                (node, node_name)
            }
            _ => (NodeId::from_u128(0), "remote".to_owned()),
        };
        was_connected = true;
        let (reader, writer) = tokio::io::split(stream);
        let reader: Box<dyn AsyncRead + Unpin + Send> = Box::new(reader);
        let writer: Box<dyn AsyncWrite + Unpin + Send> = Box::new(writer);
        let (connection_sender, mut connection_inbox) = mpsc::unbounded_channel();
        tokio::spawn(read_connection(reader, connection_sender.clone()));
        let (outgoing_commands, outgoing_receiver) = mpsc::unbounded_channel();
        let command_writer = tokio::spawn(write_command_queue(
            writer,
            outgoing_receiver,
            connection_sender,
        ));
        let disconnected = run_remote_connection(
            outgoing_commands,
            &mut inbox,
            &mut connection_inbox,
            &events,
            &mut after_seq,
            &mut next_command_id,
            &mut unacked,
        )
        .await;
        command_writer.abort();
        if !disconnected {
            return;
        }
        let _ = events.send(EngineEvent::RemoteNode {
            node,
            name: node_name.clone(),
            connected: false,
        });
        notice(
            &events,
            NoticeLevel::Warning,
            format!("Disconnected from remote Hyperlattice node {node_name}; reconnecting"),
        );
    }
}

async fn write_command<W>(writer: &mut W, id: u64, command: &EngineCommand) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    write_frame(writer, &EngineClientFrameRef::Command { id, command }).await
}

async fn write_command_queue(
    mut writer: Box<dyn AsyncWrite + Unpin + Send>,
    mut outgoing: mpsc::UnboundedReceiver<(u64, Arc<EngineCommand>)>,
    connection_sender: mpsc::UnboundedSender<ConnectionMessage>,
) {
    while let Some((id, command)) = outgoing.recv().await {
        if write_command(&mut writer, id, &command).await.is_err() {
            let _ = connection_sender.send(ConnectionMessage::Disconnected);
            return;
        }
    }
}

async fn run_remote_connection(
    outgoing_commands: mpsc::UnboundedSender<(u64, Arc<EngineCommand>)>,
    inbox: &mut mpsc::UnboundedReceiver<EngineCommand>,
    connection_inbox: &mut mpsc::UnboundedReceiver<ConnectionMessage>,
    events: &mpsc::UnboundedSender<EngineEvent>,
    after_seq: &mut Option<u64>,
    next_command_id: &mut u64,
    unacked: &mut BTreeMap<u64, Arc<EngineCommand>>,
) -> bool {
    for (id, command) in unacked.iter() {
        if outgoing_commands.send((*id, Arc::clone(command))).is_err() {
            return true;
        }
    }
    loop {
        tokio::select! {
            command = inbox.recv() => {
                let Some(command) = command else {
                    return false;
                };
                if matches!(command, EngineCommand::Shutdown) {
                    return false;
                }
                let id = *next_command_id;
                *next_command_id = next_command_id.saturating_add(1).max(1);
                let command = Arc::new(command);
                unacked.insert(id, Arc::clone(&command));
                if outgoing_commands.send((id, command)).is_err() {
                    return true;
                }
            }
            message = connection_inbox.recv() => {
                match message {
                    Some(ConnectionMessage::Frame(EngineServerFrame::Event { seq, event })) => {
                        *after_seq = Some(after_seq.map_or(seq, |seen| seen.max(seq)));
                        if events.send(event).is_err() {
                            return false;
                        }
                    }
                    Some(ConnectionMessage::Frame(EngineServerFrame::CommandAck { id })) => {
                        unacked.remove(&id);
                    }
                    Some(ConnectionMessage::Frame(EngineServerFrame::Error { message })) => {
                        notice(events, NoticeLevel::Error, format!("Remote engine error: {message}"));
                        return true;
                    }
                    Some(ConnectionMessage::Frame(EngineServerFrame::HelloOk { .. } | EngineServerFrame::Ping)) => {}
                    Some(ConnectionMessage::Disconnected) | None => return true,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hl_core::Snapshot;
    use std::sync::atomic::AtomicUsize;

    fn frame_roundtrip(frame: EngineClientFrame) {
        let bytes = encode_frame(&frame).unwrap();
        assert!(bytes.len() > 4);
    }

    #[tokio::test]
    async fn frame_queue_enforces_and_releases_byte_budget() {
        let (sender, mut receiver) = frame_queue(8);
        sender.send(Arc::new(vec![0_u8; 8])).unwrap();
        assert!(sender.send(Arc::new(vec![1_u8])).is_err());
        let queued = receiver.recv().await.unwrap();
        drop(queued);
        sender.send(Arc::new(vec![1_u8])).unwrap();
    }

    #[tokio::test]
    async fn frame_queue_waits_for_replay_budget_without_dropping_frames() {
        let (sender, mut receiver) = frame_queue(8);
        sender.send(Arc::new(vec![0_u8; 8])).unwrap();
        let waiting = tokio::spawn({
            let sender = FrameQueueSender {
                frames: sender.frames.clone(),
                permits: Arc::clone(&sender.permits),
                capacity: sender.capacity,
            };
            async move { sender.send_wait(Arc::new(vec![1_u8; 8])).await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        drop(receiver.recv().await.unwrap());
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn oversized_frames_still_use_the_full_byte_budget() {
        let (sender, _receiver) = frame_queue(8);
        sender.send(Arc::new(vec![0_u8; 32])).unwrap();
        assert!(sender.send(Arc::new(vec![1_u8])).is_err());
    }

    #[test]
    fn client_frames_encode_within_remote_limit() {
        frame_roundtrip(EngineClientFrame::Stop);
    }

    #[test]
    fn journal_replays_only_missed_contiguous_events() {
        let mut journal = Journal::default();
        for seq in 1..=4 {
            journal
                .push(
                    Arc::new(JournalEntry {
                        seq,
                        frame: Arc::new(vec![seq as u8]),
                    }),
                    false,
                )
                .unwrap();
        }
        let replay = journal.replay(Some(2));
        let sequences: Vec<_> = replay.iter().map(|entry| entry.seq).collect();
        assert_eq!(sequences, vec![3, 4]);
    }

    #[test]
    fn journal_get_finds_entries_after_sequence_gaps() {
        let mut journal = Journal::default();
        for seq in [1, 2, 7] {
            journal.push_in_memory(
                Arc::new(JournalEntry {
                    seq,
                    frame: Arc::new(vec![seq as u8]),
                }),
                false,
            );
        }
        assert_eq!(journal.get(7).unwrap().seq, 7);
        assert!(journal.get(3).is_none());
    }

    #[test]
    fn journal_resynchronizes_when_a_gap_is_detected() {
        let mut journal = Journal::default();
        for seq in 3..=4 {
            journal
                .push(
                    Arc::new(JournalEntry {
                        seq,
                        frame: Arc::new(vec![seq as u8]),
                    }),
                    false,
                )
                .unwrap();
        }
        let replay = journal.replay(Some(1));
        let sequences: Vec<_> = replay.iter().map(|entry| entry.seq).collect();
        assert_eq!(sequences, vec![3, 4]);
    }

    #[tokio::test]
    async fn remote_engine_forwards_commands_and_events() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let token = "token".to_owned();
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            token.clone(),
            NodeId::from_u128(7),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let mut client = connect_remote(RemoteClientOptions {
            endpoint: endpoint.clone(),
            token,
            client: "test".into(),
        });
        engine_outbox
            .send(EngineEvent::Snapshot(Snapshot::default()))
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(event) = client.events.recv().await
                    && matches!(event, EngineEvent::Snapshot(_))
                {
                    break;
                }
            }
        })
        .await;
        assert!(received.is_ok());
        client
            .commands
            .send(EngineCommand::SearchHistory {
                query: "needle".into(),
                limit: 3,
            })
            .unwrap();
        let command = tokio::time::timeout(Duration::from_secs(2), engine_inbox.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(command, EngineCommand::SearchHistory { .. }));
        server.abort();
    }

    async fn receive_snapshot(client: &mut EngineHandle) -> bool {
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = client.events.recv().await {
                if matches!(event, EngineEvent::Snapshot(_)) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }

    #[tokio::test]
    async fn remote_engine_fans_out_and_replays_to_multiple_clients() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let token = "token".to_owned();
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            token.clone(),
            NodeId::from_u128(8),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let connect = |name: &'static str| {
            connect_remote(RemoteClientOptions {
                endpoint: endpoint.clone(),
                token: token.clone(),
                client: name.into(),
            })
        };
        let mut first = connect("first");
        let mut second = connect("second");
        engine_outbox
            .send(EngineEvent::Snapshot(Snapshot::default()))
            .unwrap();
        assert!(receive_snapshot(&mut first).await);
        assert!(receive_snapshot(&mut second).await);
        let mut late = connect("late");
        assert!(receive_snapshot(&mut late).await);
        server.abort();
    }

    #[tokio::test]
    async fn remote_engine_rejects_an_invalid_token() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "right".into(),
            NodeId::from_u128(9),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let result = connect_and_hello(&endpoint, "wrong", "test", "test-client", None).await;
        assert!(result.is_err());
        server.abort();
    }

    #[test]
    fn persistent_journal_reloads_sequences_and_snapshots_replace_state() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let frame = |seq: u64| {
            Arc::new(
                encode_frame(&EngineServerFrame::Event {
                    seq,
                    event: EngineEvent::Snapshot(Snapshot::default()),
                })
                .unwrap(),
            )
        };
        let mut journal = Journal::load(&path).unwrap();
        journal
            .push(
                Arc::new(JournalEntry {
                    seq: 1,
                    frame: frame(1),
                }),
                false,
            )
            .unwrap();
        drop(journal);

        let mut journal = Journal::load(&path).unwrap();
        assert_eq!(journal.latest_seq(), 1);
        assert_eq!(journal.replay(None).len(), 1);
        journal
            .push(
                Arc::new(JournalEntry {
                    seq: 2,
                    frame: frame(2),
                }),
                true,
            )
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        assert_eq!(journal.latest_seq(), 2);
        assert_eq!(journal.replay(None).len(), 1);
        assert_eq!(journal.replay(Some(1)).len(), 1);
    }

    #[tokio::test]
    async fn persistent_journal_continues_sequence_numbers_after_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let event = EngineEvent::Snapshot(Snapshot::default());
        let frame = Arc::new(
            encode_frame(&EngineServerFrameRef::Event {
                seq: 41,
                event: &event,
            })
            .unwrap(),
        );
        let mut journal = Journal::load(&path).unwrap();
        journal
            .push(Arc::new(JournalEntry { seq: 41, frame }), false)
            .unwrap();
        drop(journal);

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine_inner(
            listener,
            "token".into(),
            NodeId::from_u128(12),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
            Some(path),
            Vec::new(),
        ));
        tokio::task::yield_now().await;
        let (_stream, hello) =
            connect_and_hello(&endpoint, "token", "test", "test-client", Some(41))
                .await
                .unwrap();
        assert!(matches!(
            hello,
            EngineServerFrame::HelloOk { latest_seq: 41, .. }
        ));
        server.abort();
    }

    #[tokio::test]
    async fn daemon_peer_file_updates_emit_federated_node_events() {
        let mars_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let mars_endpoint = format!("tcp://{}", mars_listener.local_addr().unwrap());
        let (mars_commands, _mars_inbox) = mpsc::unbounded_channel();
        let (_mars_outbox, mars_events) = mpsc::unbounded_channel();
        let mars = tokio::spawn(serve_remote_engine(
            mars_listener,
            "mars-token".into(),
            NodeId::from_u128(30),
            "mars".into(),
            EngineHandle {
                commands: mars_commands,
                events: mars_events,
            },
        ));

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("daemon");
        std::fs::create_dir_all(&root).unwrap();
        let earth_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let earth_endpoint = format!("tcp://{}", earth_listener.local_addr().unwrap());
        let (earth_commands, _earth_inbox) = mpsc::unbounded_channel();
        let (_earth_outbox, earth_events) = mpsc::unbounded_channel();
        let earth = tokio::spawn(serve_remote_engine_inner(
            earth_listener,
            "earth-token".into(),
            NodeId::from_u128(31),
            "earth".into(),
            EngineHandle {
                commands: earth_commands,
                events: earth_events,
            },
            Some(root.join("events.journal")),
            Vec::new(),
        ));
        tokio::task::yield_now().await;
        let mut client = connect_remote(RemoteClientOptions {
            endpoint: earth_endpoint,
            token: "earth-token".into(),
            client: "test".into(),
        });
        write_daemon_peers(
            &root,
            &[DaemonPeer {
                name: "mars".into(),
                endpoint: mars_endpoint,
                token: "mars-token".into(),
            }],
        )
        .unwrap();
        let saw_peer = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = client.events.recv().await {
                if matches!(
                    event,
                    EngineEvent::PeerNode {
                        node,
                        connected: true,
                        ..
                    } if node == NodeId::from_u128(30)
                ) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        assert!(saw_peer);
        earth.abort();
        mars.abort();
    }

    #[tokio::test]
    async fn client_retransmits_unacked_commands_after_reconnecting() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut first_client_id = None;
            for connection in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let payload = read_frame(&mut stream).await.unwrap().unwrap();
                let hello: EngineClientFrame = decode_frame(&payload).unwrap();
                let EngineClientFrame::Hello { client_id, .. } = hello else {
                    panic!("client did not hello");
                };
                if let Some(first) = &first_client_id {
                    assert_eq!(first, &client_id);
                } else {
                    first_client_id = Some(client_id);
                }
                write_frame(
                    &mut stream,
                    &EngineServerFrame::HelloOk {
                        protocol: REMOTE_ENGINE_PROTOCOL,
                        node: NodeId::from_u128(14),
                        node_name: "test-node".into(),
                        latest_seq: 0,
                    },
                )
                .await
                .unwrap();
                let payload = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut stream))
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let frame: EngineClientFrame = decode_frame(&payload).unwrap();
                assert!(matches!(
                    frame,
                    EngineClientFrame::Command {
                        id: 1,
                        command: EngineCommand::SearchHistory { .. }
                    }
                ));
                if connection == 1 {
                    write_frame(&mut stream, &EngineServerFrame::CommandAck { id: 1 })
                        .await
                        .unwrap();
                }
            }
        });
        let client = connect_remote(RemoteClientOptions {
            endpoint,
            token: "unused-by-this-server".into(),
            client: "test".into(),
        });
        client
            .commands
            .send(EngineCommand::SearchHistory {
                query: "needle".into(),
                limit: 3,
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn duplicate_command_ids_are_acknowledged_but_forwarded_once() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(13),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let (mut stream, _hello) =
            connect_and_hello(&endpoint, "token", "test", "stable-client", None)
                .await
                .unwrap();
        let command = || EngineCommand::SearchHistory {
            query: "needle".into(),
            limit: 3,
        };
        write_frame(
            &mut stream,
            &EngineClientFrame::Command {
                id: 1,
                command: command(),
            },
        )
        .await
        .unwrap();
        let mut acks = 0;
        while acks < 1 {
            let payload = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut stream))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if matches!(
                decode_frame::<EngineServerFrame>(&payload).unwrap(),
                EngineServerFrame::CommandAck { id: 1 }
            ) {
                acks += 1;
            }
        }
        let first = tokio::time::timeout(Duration::from_secs(2), engine_inbox.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first, EngineCommand::SearchHistory { .. }));

        write_frame(
            &mut stream,
            &EngineClientFrame::Command {
                id: 1,
                command: command(),
            },
        )
        .await
        .unwrap();
        while acks < 2 {
            let payload = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut stream))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            if matches!(
                decode_frame::<EngineServerFrame>(&payload).unwrap(),
                EngineServerFrame::CommandAck { id: 1 }
            ) {
                acks += 1;
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), engine_inbox.recv())
                .await
                .is_err()
        );
        server.abort();
    }

    #[test]
    fn borrowed_command_encoding_matches_owned_wire_format() {
        let command = EngineCommand::SearchHistory {
            query: "needle".into(),
            limit: 3,
        };
        let owned = encode_frame(&EngineClientFrame::Command {
            id: 9,
            command: command.clone(),
        })
        .unwrap();
        let borrowed = encode_frame(&EngineClientFrameRef::Command {
            id: 9,
            command: &command,
        })
        .unwrap();
        assert_eq!(owned, borrowed);
    }

    #[test]
    fn borrowed_event_encoding_matches_owned_wire_format() {
        let event = EngineEvent::History {
            session: hl_core::SessionId::from_u128(1),
            events: vec![hl_core::AgentEvent::UserMessage("hello".into())],
            complete: true,
        };
        let owned = encode_frame(&EngineServerFrame::Event {
            seq: 7,
            event: event.clone(),
        })
        .unwrap();
        let borrowed = encode_frame(&EngineServerFrameRef::Event {
            seq: 7,
            event: &event,
        })
        .unwrap();
        assert_eq!(owned, borrowed);
    }

    async fn compressed_event_roundtrip(len: usize) -> (usize, usize) {
        let event = EngineEvent::Agent {
            session: hl_core::SessionId::from_u128(11),
            event: hl_core::AgentEvent::TextDelta("compress me\n".repeat(len)),
        };
        let raw = bincode::serialize(&EngineServerFrame::Event {
            seq: 1,
            event: event.clone(),
        })
        .unwrap()
        .len();
        let encoded = encode_frame(&EngineServerFrameRef::Event {
            seq: 1,
            event: &event,
        })
        .unwrap();
        let mut bytes = &encoded[..];
        let payload = read_frame(&mut bytes).await.unwrap().unwrap();
        let decoded: EngineServerFrame = decode_frame(&payload).unwrap();
        assert!(matches!(decoded, EngineServerFrame::Event { seq: 1, .. }));
        (raw, encoded.len())
    }

    #[tokio::test]
    async fn large_frames_roundtrip_with_high_compression() {
        let (raw, encoded) = compressed_event_roundtrip(768).await;
        assert!(raw as f64 / encoded as f64 > 20.0, "{raw} / {encoded}");
    }

    #[tokio::test]
    async fn medium_frames_roundtrip_with_lz4_compression() {
        let (raw, encoded) = compressed_event_roundtrip(80).await;
        assert!(encoded < raw, "{encoded} < {raw}");
    }

    #[test]
    #[ignore = "manual performance benchmark"]
    fn benchmark_compressed_delta_replay() {
        use std::time::Instant;

        let text = "compile finished: 42 tests passed in 0.42s\n".repeat(256);
        let event = EngineEvent::Agent {
            session: hl_core::SessionId::from_u128(7),
            event: hl_core::AgentEvent::TextDelta(text),
        };
        let raw = bincode::serialize(&EngineServerFrame::Event {
            seq: 1,
            event: event.clone(),
        })
        .unwrap();
        let compressed = encode_frame(&EngineServerFrameRef::Event {
            seq: 1,
            event: &event,
        })
        .unwrap();

        let mut journal = Journal::default();
        let encode_start = Instant::now();
        for seq in 1..=4096 {
            let frame = Arc::new(
                encode_frame(&EngineServerFrameRef::Event { seq, event: &event }).unwrap(),
            );
            journal
                .push(Arc::new(JournalEntry { seq, frame }), false)
                .unwrap();
        }
        let encode_elapsed = encode_start.elapsed();

        let full_start = Instant::now();
        let full: Vec<_> = journal.replay(None);
        let full_elapsed = full_start.elapsed();
        let full_bytes: usize = full.iter().map(|entry| entry.frame.len()).sum();

        let delta_start = Instant::now();
        let delta: Vec<_> = journal.replay(Some(4095));
        let delta_elapsed = delta_start.elapsed();
        let delta_bytes: usize = delta.iter().map(|entry| entry.frame.len()).sum();

        let temp = tempfile::tempdir().unwrap();
        let mut persistent = Journal::load(&temp.path().join("events.journal")).unwrap();
        let persistent_frame = Arc::new(
            encode_frame(&EngineServerFrameRef::Event {
                seq: 1,
                event: &event,
            })
            .unwrap(),
        );
        let persistent_start = Instant::now();
        for seq in 1..=4096 {
            persistent
                .push(
                    Arc::new(JournalEntry {
                        seq,
                        frame: Arc::clone(&persistent_frame),
                    }),
                    false,
                )
                .unwrap();
        }
        let persistent_append_elapsed = persistent_start.elapsed();
        drop(persistent);

        let report = serde_json::json!({
            "event_raw_bytes": raw.len() + 4,
            "event_compressed_frame_bytes": compressed.len(),
            "compression_ratio": raw.len() as f64 / compressed.len() as f64,
            "journal_events": 4096,
            "journal_retained_bytes": journal.bytes,
            "encode_4096_events_ms": encode_elapsed.as_secs_f64() * 1000.0,
            "full_replay_events": full.len(),
            "full_replay_bytes": full_bytes,
            "full_replay_us": full_elapsed.as_micros(),
            "delta_replay_events": delta.len(),
            "delta_replay_bytes": delta_bytes,
            "delta_replay_us": delta_elapsed.as_micros(),
            "delta_byte_reduction": full_bytes as f64 / delta_bytes.max(1) as f64,
            "persistent_append_4096_ms": persistent_append_elapsed.as_secs_f64() * 1000.0,
            "persistent_appends_per_second": 4096.0 / persistent_append_elapsed.as_secs_f64().max(0.000001),
        });
        let path = std::env::temp_dir().join("hyperlattice-remote-benchmark.json");
        std::fs::write(&path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
        println!(
            "remote benchmark written to {}\n{}",
            path.display(),
            serde_json::to_string_pretty(&report).unwrap()
        );
    }

    #[test]
    fn bincode_event_frames_are_compact() {
        static EVENTS: AtomicUsize = AtomicUsize::new(0);
        let event = EngineEvent::History {
            session: hl_core::SessionId::from_u128(1),
            events: vec![hl_core::AgentEvent::UserMessage("x".repeat(1024))],
            complete: false,
        };
        EVENTS.fetch_add(1, Ordering::Relaxed);
        let binary = bincode::serialize(&event).unwrap();
        let json = serde_json::to_vec(&event).unwrap();
        assert!(binary.len() < json.len());
    }
}

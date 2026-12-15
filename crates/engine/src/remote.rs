use crate::EngineHandle;
use crate::live::{self, LiveOptions};
use eyre::{Context as _, Result, bail, eyre};
use hl_core::{
    Account, AccountId, AgentEvent, EngineCommand, EngineEvent, NodeCapabilities, NodeId, NodeLoad,
    NodeSessionSummary, NodeStatus, Notice, NoticeLevel, Project, ProjectId, ProviderId, RequestId,
    SessionConfig, SessionId, SessionMeta, SessionStatus, TurnQueueChange, TurnQueueEntry,
    TurnQueueId, UsageState, apply_turn_queue_changes,
};
use hl_transport::{Transport, open_transport, ssh_command, ssh_remote_address};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::{
    BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque, hash_map::Entry,
};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore, broadcast, mpsc};
use uuid::Uuid;

pub const REMOTE_ENGINE_PROTOCOL: u16 = 20;
pub const MAX_REMOTE_FRAME: usize = 96 * 1024 * 1024;
pub const DEFAULT_REMOTE_ENGINE_PORT: u16 = 7412;
pub const DEFAULT_MUX_PROXY_ADDRESS: &str = "127.0.0.1:7411";
const FRAME_COMPRESSED_LZ4: u32 = 1 << 31;
const FRAME_COMPRESSED_ZSTD: u32 = 1 << 30;
const FRAME_FLAGS: u32 = FRAME_COMPRESSED_LZ4 | FRAME_COMPRESSED_ZSTD;
const COMPRESSION_THRESHOLD: usize = 256;
const ZSTD_COMPRESSION_THRESHOLD: usize = 4096;
const JOURNAL_EVENT_LIMIT: usize = 4096;
const JOURNAL_BYTE_LIMIT: usize = 16 * 1024 * 1024;
const JOURNAL_COMPACT_BYTES: u64 = (JOURNAL_BYTE_LIMIT * 2) as u64;
const JOURNAL_MAGIC_V2: &[u8; 8] = b"HLENJRN2";
const JOURNAL_MAGIC_V3: &[u8; 8] = b"HLENJRN3";
const JOURNAL_MAGIC: &[u8; 8] = b"HLENJRN4";
// V4 records extend V2's sequence/length header with archive membership flags,
// a compact critical-class tag, and two reserved bytes. The flags let compaction
// archive critical frames without making them part of the ordinary replay window
// after a reload; the tag lets ordinary frames skip decode-time classification.
const JOURNAL_RECORD_ORDINARY: u8 = 1;
const JOURNAL_RECORD_CRITICAL: u8 = 2;
const JOURNAL_RECORD_BASE: u8 = 4;
const JOURNAL_RECORD_HEADER_BYTES: usize = 16;
const JOURNAL_WRITE_BATCH_BYTES: usize = 64 * 1024;
const JOURNAL_LOAD_BATCH_BYTES: usize = 1024 * 1024;
const JOURNAL_LOAD_BATCH_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const JOURNAL_CRITICAL_BYTE_LIMIT: usize = JOURNAL_BYTE_LIMIT / 4;
const CLIENT_QUEUE: usize = 4096;
const CLIENT_QUEUE_BYTES: usize = 8 * 1024 * 1024;
const EVENT_COALESCE_LIMIT: usize = 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(4);
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(12);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
const FIRST_FRAME_LIMIT: usize = 16 * 1024;
const MUX_FRAME_HELLO: u8 = 1;

fn default_include_sessions() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default)]
struct HelloOptions {
    protocol: Option<u16>,
    after_seq: Option<u64>,
    skip_replay: bool,
    control_snapshot: bool,
    include_sessions: bool,
    probe_only: bool,
    session_summary_version: Option<u64>,
    session_summary_epoch: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineClientFrame {
    Hello {
        token: String,
        protocol: u16,
        client: String,
        client_id: String,
        after_seq: Option<u64>,
        #[serde(default)]
        skip_replay: bool,
        #[serde(default)]
        control_snapshot: bool,
        #[serde(default = "default_include_sessions")]
        include_sessions: bool,
        #[serde(default)]
        probe_only: bool,
        #[serde(default)]
        session_summary_version: Option<u64>,
        #[serde(default)]
        session_summary_epoch: Option<u64>,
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
        skip_replay: bool,
        control_snapshot: bool,
        include_sessions: bool,
        probe_only: bool,
        session_summary_version: Option<u64>,
        session_summary_epoch: Option<u64>,
    },
    Command {
        id: u64,
        command: &'a EngineCommand,
    },
    #[allow(dead_code)]
    Stop,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EngineServerFrame {
    HelloOk {
        protocol: u16,
        node: NodeId,
        node_name: String,
        latest_seq: u64,
        capabilities: NodeCapabilities,
        load: NodeLoad,
        sessions: Vec<NodeSessionSummary>,
        snapshot: Option<Box<hl_core::Snapshot>>,
        epoch: Option<u64>,
        session_summary_version: u64,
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
    Events {
        events: Vec<(u64, EngineEvent)>,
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
        capabilities: &'a NodeCapabilities,
        load: &'a NodeLoad,
        sessions: &'a [NodeSessionSummary],
        snapshot: Option<&'a hl_core::Snapshot>,
        epoch: Option<u64>,
        session_summary_version: u64,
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
    #[allow(dead_code)]
    Events {
        events: Vec<(u64, &'a EngineEvent)>,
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
pub struct DaemonPeerStatus {
    pub name: String,
    pub endpoint: String,
    pub node: Option<NodeId>,
    pub node_name: Option<String>,
    pub connected: bool,
    #[serde(default)]
    pub capabilities: Option<NodeCapabilities>,
    #[serde(default)]
    pub load: Option<NodeLoad>,
    #[serde(default)]
    pub sessions: Vec<NodeSessionSummary>,
    pub checked: chrono::DateTime<chrono::Utc>,
    pub error: Option<String>,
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

pub fn daemon_peer_status_file(root: &Path) -> PathBuf {
    root.join("peers.status.json")
}

pub fn read_daemon_peer_status(root: &Path) -> Vec<DaemonPeerStatus> {
    serde_json::from_slice(&std::fs::read(daemon_peer_status_file(root)).unwrap_or_default())
        .unwrap_or_default()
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
    std::fs::create_dir_all(root)?;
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

fn encode_payload_frame(payload: Vec<u8>) -> bincode::Result<Vec<u8>> {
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

fn encode_frame(frame: &impl Serialize) -> bincode::Result<Vec<u8>> {
    encode_payload_frame(bincode::serialize(frame)?)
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

fn decompress_frame_payload_with_limit(
    compression: u32,
    mut payload: Vec<u8>,
    limit: usize,
) -> Result<Vec<u8>> {
    match compression {
        0 => {}
        FRAME_COMPRESSED_LZ4 => {
            if payload.len() < 4 {
                bail!("compressed remote engine frame is truncated");
            }
            let decompressed_len = u32::from_le_bytes(payload[..4].try_into()?) as usize;
            if decompressed_len > limit {
                bail!("decompressed remote engine frame is too large");
            }
            payload = lz4_flex::block::decompress_size_prepended(&payload)?;
        }
        FRAME_COMPRESSED_ZSTD => {
            if payload.len() < 4 {
                bail!("compressed remote engine frame is truncated");
            }
            let decompressed_len = u32::from_le_bytes(payload[..4].try_into()?) as usize;
            if decompressed_len > limit {
                bail!("decompressed remote engine frame is too large");
            }
            payload = zstd::bulk::decompress(&payload[4..], decompressed_len)?;
        }
        _ => bail!("remote engine frame uses an unknown compression format"),
    }
    Ok(payload)
}

fn decompress_frame_payload(compression: u32, payload: Vec<u8>) -> Result<Vec<u8>> {
    decompress_frame_payload_with_limit(compression, payload, MAX_REMOTE_FRAME)
}

fn decode_encoded_payload(wire: &[u8]) -> Result<Vec<u8>> {
    if wire.len() < 4 {
        bail!("encoded remote engine frame is truncated");
    }
    let header = u32::from_le_bytes(wire[..4].try_into()?);
    let compression = header & FRAME_FLAGS;
    let length = (header & !FRAME_FLAGS) as usize;
    if wire.len() != length + 4 {
        bail!("encoded remote engine frame length does not match its payload");
    }
    decompress_frame_payload(compression, wire[4..].to_vec())
}

fn decode_encoded_frame<T>(wire: &[u8]) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    decode_frame(&decode_encoded_payload(wire)?)
}

fn migrate_legacy_encoded_frame(frame: &Arc<Vec<u8>>) -> Arc<Vec<u8>> {
    if decode_encoded_frame::<EngineServerFrame>(frame).is_ok() {
        return Arc::clone(frame);
    }
    let Ok(payload) = decode_encoded_payload(frame) else {
        return Arc::clone(frame);
    };
    // Older usage records have no reasoning field. The remaining fields are
    // a u64 context window and an optional f64 cost. Accept only exact encodings.
    for tail in [9, 17] {
        if let Some(at) = payload.len().checked_sub(tail) {
            let mut candidate = payload.clone();
            candidate.insert(at, 0);
            if let Ok(
                decoded @ EngineServerFrame::Event {
                    event: EngineEvent::TokenUsage { .. },
                    ..
                },
            ) = decode_frame::<EngineServerFrame>(&candidate)
                && bincode::serialize(&decoded).is_ok_and(|bytes| bytes == candidate)
                && let Ok(encoded) = encode_frame(&decoded)
            {
                return Arc::new(encoded);
            }
        }
    }
    let upgrade = |suffix: &[u8], legacy_config: bool| {
        let mut upgraded = payload.clone();
        upgraded.extend_from_slice(suffix);
        let decoded = decode_frame::<EngineServerFrame>(&upgraded).ok()?;
        let matches = match (&decoded, legacy_config) {
            (
                EngineServerFrame::Event {
                    event: EngineEvent::SessionConfig { config, .. },
                    ..
                },
                true,
            ) => config.usage_resume_reset.is_none(),
            (
                EngineServerFrame::Event {
                    event: EngineEvent::Snapshot(snapshot),
                    ..
                },
                false,
            ) => snapshot.configs.is_empty(),
            _ => false,
        };
        matches.then_some(decoded)
    };
    for (suffix, legacy_config) in [(vec![0], true), (vec![0; 8], false)] {
        if let Some(decoded) = upgrade(&suffix, legacy_config)
            && let Ok(encoded) = encode_frame(&decoded)
        {
            return Arc::new(encoded);
        }
    }
    Arc::clone(frame)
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
    Ok(Some(decompress_frame_payload(compression, payload)?))
}

fn decode_frame<T>(payload: &[u8]) -> Result<T>
where
    T: for<'de> Deserialize<'de>,
{
    Ok(bincode::deserialize(payload)?)
}

fn upgrade_legacy_snapshot_frame(wire: &[u8]) -> Option<Vec<u8>> {
    let payload = decode_encoded_payload(wire).ok()?;
    if decode_frame::<EngineServerFrame>(&payload).is_ok() || payload.len() < 16 {
        return None;
    }
    let server_event = bincode::serialize(&EngineServerFrame::Event {
        seq: 0,
        event: EngineEvent::Snapshot(hl_core::Snapshot::default()),
    })
    .ok()?;
    let snapshot_event =
        bincode::serialize(&EngineEvent::Snapshot(hl_core::Snapshot::default())).ok()?;
    if payload[..4] != server_event[..4] || payload[12..16] != snapshot_event[..4] {
        return None;
    }
    let mut upgraded = payload;
    // Trailing compatibility-sensitive Snapshot fields are empty in their
    // default encoding: a one-byte absent workspace plus three empty vectors.
    // bincode's legacy decoder permits additional trailing bytes, so this also
    // upgrades snapshots that already have some of those fields.
    upgraded.extend_from_slice(&[0_u8; 25]);
    decode_frame::<EngineServerFrame>(&upgraded).ok()?;
    encode_payload_frame(upgraded).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ReplayStateKey {
    TokenUsage(SessionId),
    SessionStatus(SessionId),
    TurnQueue(SessionId),
    SessionConfig(SessionId),
    SessionGoal(SessionId),
    PromptCommands(SessionId),
    Capabilities(AccountId),
    Usage(AccountId),
    TokenSpend(AccountId),
    McpStatus(AccountId),
}

fn replay_state_key(event: &EngineEvent) -> Option<ReplayStateKey> {
    match event {
        EngineEvent::TokenUsage { session, .. } => Some(ReplayStateKey::TokenUsage(*session)),
        EngineEvent::SessionStatus { session, .. } => Some(ReplayStateKey::SessionStatus(*session)),
        EngineEvent::TurnQueue { session, .. } => Some(ReplayStateKey::TurnQueue(*session)),
        EngineEvent::SessionConfig { session, .. } => Some(ReplayStateKey::SessionConfig(*session)),
        EngineEvent::SessionGoal { session, .. } => Some(ReplayStateKey::SessionGoal(*session)),
        EngineEvent::PromptCommands { session, .. } => {
            Some(ReplayStateKey::PromptCommands(*session))
        }
        EngineEvent::Capabilities { account, .. } => Some(ReplayStateKey::Capabilities(*account)),
        EngineEvent::Usage { account, .. } => Some(ReplayStateKey::Usage(*account)),
        EngineEvent::TokenSpend { account, .. } => Some(ReplayStateKey::TokenSpend(*account)),
        EngineEvent::McpStatus { account, .. } => Some(ReplayStateKey::McpStatus(*account)),
        _ => None,
    }
}

fn compact_replay(entries: Vec<Arc<JournalEntry>>) -> Vec<Arc<JournalEntry>> {
    let mut newer = HashSet::new();
    let mut keep = vec![true; entries.len()];
    for (index, entry) in entries.iter().enumerate().rev() {
        if let ReplayClass::State(key) = entry.replay_class()
            && !newer.insert(key)
        {
            keep[index] = false;
        }
    }
    entries
        .into_iter()
        .zip(keep)
        .filter_map(|(entry, keep)| keep.then_some(entry))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReplayClass {
    State(ReplayStateKey),
    TurnQueueChanges(SessionId),
    Critical(CriticalJournalAction),
    Other,
}

fn encoded_frame_replay_class(frame: &[u8]) -> ReplayClass {
    decode_encoded_frame::<EngineServerFrame>(frame)
        .ok()
        .map(|frame| match frame {
            EngineServerFrame::Event { event, .. } => replay_class(&event),
            _ => ReplayClass::Other,
        })
        .unwrap_or(ReplayClass::Other)
}

fn replay_class(event: &EngineEvent) -> ReplayClass {
    let critical = critical_journal_action(event);
    if critical != CriticalJournalAction::None {
        return ReplayClass::Critical(critical);
    }
    match event {
        EngineEvent::TurnQueueChanges { session, .. } => ReplayClass::TurnQueueChanges(*session),
        event => replay_state_key(event)
            .map(ReplayClass::State)
            .unwrap_or(ReplayClass::Other),
    }
}

struct JournalEntry {
    seq: u64,
    frame: Arc<Vec<u8>>,
    replay_class: OnceLock<ReplayClass>,
    critical_action: OnceLock<CriticalJournalAction>,
}

impl JournalEntry {
    fn new(seq: u64, frame: Arc<Vec<u8>>) -> Self {
        Self {
            seq,
            frame,
            replay_class: OnceLock::new(),
            critical_action: OnceLock::new(),
        }
    }

    fn with_replay_class(seq: u64, frame: Arc<Vec<u8>>, class: ReplayClass) -> Self {
        let entry = Self::new(seq, frame);
        let _ = entry.replay_class.set(class);
        let critical_action = match class {
            ReplayClass::Critical(action) => action,
            _ => CriticalJournalAction::None,
        };
        let _ = entry.critical_action.set(critical_action);
        entry
    }

    fn with_critical_action(
        seq: u64,
        frame: Arc<Vec<u8>>,
        critical_action: CriticalJournalAction,
    ) -> Self {
        let entry = Self::new(seq, frame);
        let _ = entry.critical_action.set(critical_action);
        entry
    }

    fn replay_class(&self) -> ReplayClass {
        *self
            .replay_class
            .get_or_init(|| encoded_frame_replay_class(&self.frame))
    }

    fn critical_action(&self) -> CriticalJournalAction {
        *self
            .critical_action
            .get_or_init(|| match encoded_frame_replay_class(&self.frame) {
                ReplayClass::Critical(action) => action,
                _ => CriticalJournalAction::None,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JournalStorageFormat {
    V2,
    V3,
    V4,
}

struct JournalRecord {
    entry: Arc<JournalEntry>,
    flags: u8,
}

struct JournalStorage {
    path: PathBuf,
    file: std::fs::File,
    len: u64,
    format: JournalStorageFormat,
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
            format: JournalStorageFormat::V4,
            pending: Vec::new(),
        })
    }

    fn write_header(&mut self) -> std::io::Result<()> {
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(JOURNAL_MAGIC)?;
        self.len = JOURNAL_MAGIC.len() as u64;
        self.format = JournalStorageFormat::V4;
        self.pending.clear();
        Ok(())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt as _;
            let pending_start = self.len.saturating_sub(self.pending.len() as u64);
            self.file.write_all_at(&self.pending, pending_start)?;
        }
        #[cfg(not(unix))]
        {
            self.file.seek(SeekFrom::End(0))?;
            self.file.write_all(&self.pending)?;
        }
        self.pending.clear();
        Ok(())
    }

    fn clear(&mut self) -> std::io::Result<()> {
        self.flush()?;
        self.write_header()
    }

    fn append(
        &mut self,
        seq: u64,
        frame: &[u8],
        flags: u8,
        critical_action: CriticalJournalAction,
    ) -> std::io::Result<()> {
        self.pending.extend_from_slice(&seq.to_le_bytes());
        self.pending
            .extend_from_slice(&(frame.len() as u32).to_le_bytes());
        let header_bytes = if self.format == JournalStorageFormat::V4 {
            self.pending.push(flags);
            self.pending.push(critical_journal_tag(critical_action));
            self.pending.extend_from_slice(&[0; 2]);
            JOURNAL_RECORD_HEADER_BYTES
        } else if self.format == JournalStorageFormat::V3 {
            self.pending.push(flags);
            self.pending.extend_from_slice(&[0; 3]);
            JOURNAL_RECORD_HEADER_BYTES
        } else {
            12
        };
        self.pending.extend_from_slice(frame);
        self.len += header_bytes as u64 + frame.len() as u64;
        if self.pending.len() >= JOURNAL_WRITE_BATCH_BYTES {
            self.flush()?;
        }
        Ok(())
    }

    fn compact(&mut self, records: &[JournalRecord]) -> std::io::Result<()> {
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
            for record in records {
                tmp_file.write_all(&record.entry.seq.to_le_bytes())?;
                tmp_file.write_all(&(record.entry.frame.len() as u32).to_le_bytes())?;
                tmp_file.write_all(&[
                    record.flags,
                    critical_journal_tag(record.entry.critical_action()),
                    0,
                    0,
                ])?;
                tmp_file.write_all(&record.entry.frame)?;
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
        self.format = JournalStorageFormat::V4;
        self.len = JOURNAL_MAGIC.len() as u64
            + records
                .iter()
                .map(|record| JOURNAL_RECORD_HEADER_BYTES as u64 + record.entry.frame.len() as u64)
                .sum::<u64>();
        Ok(())
    }
}

impl Drop for JournalStorage {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

fn requires_immediate_journal_flush(event: &EngineEvent) -> bool {
    match event {
        EngineEvent::SessionRemoved(_)
        | EngineEvent::SessionReverted { .. }
        | EngineEvent::SessionCleared { .. }
        | EngineEvent::SessionReplaced { .. } => true,
        EngineEvent::Agent { event, .. } => matches!(
            event,
            AgentEvent::PermissionRequest { .. }
                | AgentEvent::PermissionResolved { .. }
                | AgentEvent::QuestionRequest { .. }
                | AgentEvent::QuestionResolved { .. }
                | AgentEvent::TurnEnded(_)
                | AgentEvent::Error(_)
        ),
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CriticalJournalAction {
    #[default]
    None,
    TrackBase,
    Track(SessionId),
    Clear(SessionId),
}

fn critical_journal_tag(action: CriticalJournalAction) -> u8 {
    match action {
        CriticalJournalAction::None => 0,
        CriticalJournalAction::TrackBase => 1,
        CriticalJournalAction::Track(_) => 2,
        CriticalJournalAction::Clear(_) => 3,
    }
}

fn critical_journal_action(event: &EngineEvent) -> CriticalJournalAction {
    match event {
        EngineEvent::Snapshot(_) => CriticalJournalAction::TrackBase,
        EngineEvent::Agent { session, event } => match event {
            AgentEvent::PermissionRequest { .. }
            | AgentEvent::PermissionResolved { .. }
            | AgentEvent::QuestionRequest { .. }
            | AgentEvent::QuestionResolved { .. } => CriticalJournalAction::Track(*session),
            AgentEvent::TurnEnded(_) | AgentEvent::Error(_) => {
                CriticalJournalAction::Clear(*session)
            }
            _ => CriticalJournalAction::None,
        },
        EngineEvent::SessionRemoved(session)
        | EngineEvent::SessionReverted { session, .. }
        | EngineEvent::SessionCleared { session } => CriticalJournalAction::Clear(*session),
        EngineEvent::SessionReplaced { old, .. } => CriticalJournalAction::Clear(*old),
        _ => CriticalJournalAction::None,
    }
}

struct CriticalJournalEntry {
    entry: Arc<JournalEntry>,
    session: SessionId,
}

#[derive(Default)]
struct Journal {
    entries: VecDeque<Arc<JournalEntry>>,
    base_entry: Option<Arc<JournalEntry>>,
    base_overflowed: bool,
    critical_entries: VecDeque<CriticalJournalEntry>,
    critical_bytes: usize,
    critical_overflowed: bool,
    bytes: usize,
    storage: Option<JournalStorage>,
}

fn compact_incremental_queue_replay(
    entries: Vec<Arc<JournalEntry>>,
    current_queues: &HashMap<SessionId, Vec<TurnQueueEntry>>,
) -> Result<Vec<Arc<JournalEntry>>> {
    fn event(entry: &JournalEntry) -> Option<EngineEvent> {
        decode_encoded_frame::<EngineServerFrame>(&entry.frame)
            .ok()
            .and_then(|frame| match frame {
                EngineServerFrame::Event { event, .. } => Some(event),
                _ => None,
            })
    }

    let mut final_positions: HashMap<SessionId, usize> = HashMap::new();
    let mut visible_sessions: HashSet<SessionId> = HashSet::new();
    let mut settlements: HashMap<SessionId, (usize, Vec<TurnQueueChange>)> = HashMap::new();
    let mut settled_ids: HashMap<SessionId, HashSet<TurnQueueId>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let session = match entry.replay_class() {
            ReplayClass::TurnQueueChanges(session) => Some(session),
            ReplayClass::State(ReplayStateKey::TurnQueue(session)) => Some(session),
            _ => None,
        };
        let Some(session) = session else {
            continue;
        };
        final_positions.insert(session, index);
        match event(entry) {
            Some(EngineEvent::TurnQueue { entries, .. }) if !entries.is_empty() => {
                visible_sessions.insert(session);
            }
            Some(EngineEvent::TurnQueueChanges { changes, .. }) => {
                for change in changes {
                    match change {
                        TurnQueueChange::Enqueued { .. }
                        | TurnQueueChange::Removed { .. }
                        | TurnQueueChange::Moved { .. } => {
                            visible_sessions.insert(session);
                        }
                        TurnQueueChange::Settled { id } => {
                            if settled_ids.entry(session).or_default().insert(id) {
                                settlements
                                    .entry(session)
                                    .or_insert_with(|| (index, Vec::new()))
                                    .1
                                    .push(TurnQueueChange::Settled { id });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    for (session, queue) in current_queues {
        if !queue.is_empty() {
            visible_sessions.insert(*session);
        }
    }
    if final_positions.is_empty() {
        return Ok(entries);
    }

    let mut compacted = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        let session = match entry.replay_class() {
            ReplayClass::TurnQueueChanges(session) => Some(session),
            ReplayClass::State(ReplayStateKey::TurnQueue(session)) => Some(session),
            _ => None,
        };
        let Some(session) = session else {
            compacted.push(entry);
            continue;
        };
        if let Some((first, acknowledgements)) = settlements.get(&session)
            && *first == index
        {
            let event = EngineEvent::TurnQueueChanges {
                session,
                changes: acknowledgements.clone(),
            };
            let frame = Arc::new(encode_frame(&EngineServerFrameRef::Event {
                seq: entry.seq,
                event: &event,
            })?);
            compacted.push(Arc::new(JournalEntry::with_replay_class(
                entry.seq,
                frame,
                ReplayClass::TurnQueueChanges(session),
            )));
        }
        if final_positions.get(&session) != Some(&index) {
            continue;
        }
        if matches!(entry.replay_class(), ReplayClass::TurnQueueChanges(_)) {
            if !visible_sessions.contains(&session) {
                continue;
            }
            let entries = current_queues.get(&session).cloned().unwrap_or_default();
            let event = EngineEvent::TurnQueue { session, entries };
            let frame = Arc::new(encode_frame(&EngineServerFrameRef::Event {
                seq: entry.seq,
                event: &event,
            })?);
            compacted.push(Arc::new(JournalEntry::with_replay_class(
                entry.seq,
                frame,
                ReplayClass::State(ReplayStateKey::TurnQueue(session)),
            )));
        } else {
            compacted.push(entry);
        }
    }
    Ok(compacted)
}

impl Journal {
    fn classify_loaded_entries(loaded: &mut Vec<(u64, Arc<Vec<u8>>)>, journal: &mut Journal) {
        let classes: Vec<_> = if loaded.len() >= 32 {
            use rayon::prelude::*;
            loaded
                .par_iter()
                .map(|(_, frame)| encoded_frame_replay_class(frame))
                .collect()
        } else {
            loaded
                .iter()
                .map(|(_, frame)| encoded_frame_replay_class(frame))
                .collect()
        };
        for ((seq, frame), class) in loaded.drain(..).zip(classes) {
            let entry = Arc::new(JournalEntry::with_replay_class(seq, frame, class));
            let critical_action = match class {
                ReplayClass::Critical(action) => action,
                _ => CriticalJournalAction::None,
            };
            let replaces_state = critical_action == CriticalJournalAction::TrackBase;
            journal.push_in_memory(entry, replaces_state, critical_action);
        }
    }

    fn load(path: &Path) -> Result<Self> {
        let mut storage = JournalStorage::open(path)?;
        if storage.len == 0 {
            storage.write_header()?;
        }
        let mut journal = Journal {
            entries: VecDeque::new(),
            base_entry: None,
            base_overflowed: false,
            critical_entries: VecDeque::new(),
            critical_bytes: 0,
            critical_overflowed: false,
            bytes: 0,
            storage: None,
        };
        storage.file.seek(SeekFrom::Start(0))?;
        let mut reader = std::io::BufReader::with_capacity(256 * 1024, &mut storage.file);
        let mut magic = [0_u8; 8];
        let has_magic = reader.read_exact(&mut magic).is_ok();
        let format = if has_magic && magic == *JOURNAL_MAGIC {
            JournalStorageFormat::V4
        } else if has_magic && magic == *JOURNAL_MAGIC_V3 {
            JournalStorageFormat::V3
        } else if has_magic && magic == *JOURNAL_MAGIC_V2 {
            JournalStorageFormat::V2
        } else {
            drop(reader);
            storage.write_header()?;
            journal.storage = Some(storage);
            return Ok(journal);
        };
        storage.format = format;
        let mut valid_len = JOURNAL_MAGIC.len() as u64;
        let mut last_seq = 0;
        let mut loaded = Vec::new();
        let mut loaded_bytes = 0_usize;
        let mut loaded_decompressed_bytes = 0_usize;
        loop {
            let mut header = [0_u8; JOURNAL_RECORD_HEADER_BYTES];
            let header_bytes = if storage.format == JournalStorageFormat::V2 {
                12
            } else {
                JOURNAL_RECORD_HEADER_BYTES
            };
            if let Err(error) = reader.read_exact(&mut header[..header_bytes]) {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }
            let seq = u64::from_le_bytes(header[..8].try_into()?);
            let len = u32::from_le_bytes(header[8..12].try_into()?) as usize;
            if !(5..=MAX_REMOTE_FRAME + 4).contains(&len) || seq <= last_seq {
                break;
            }
            let (stored_flags, stored_tag) = if storage.format == JournalStorageFormat::V2 {
                (0, 0)
            } else {
                let flags = header[12];
                let tag = if storage.format == JournalStorageFormat::V4 {
                    header[13]
                } else {
                    0
                };
                let reserved_valid = if storage.format == JournalStorageFormat::V4 {
                    tag <= 3 && header[14..JOURNAL_RECORD_HEADER_BYTES] == [0; 2]
                } else {
                    header[13..JOURNAL_RECORD_HEADER_BYTES] == [0; 3]
                };
                if flags == 0
                    || flags
                        & !(JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_CRITICAL | JOURNAL_RECORD_BASE)
                        != 0
                    || !reserved_valid
                {
                    break;
                }
                (flags, tag)
            };
            let mut frame = vec![0_u8; len];
            if let Err(error) = reader.read_exact(&mut frame) {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(error.into());
            }

            let legacy_snapshot = storage.format == JournalStorageFormat::V2
                || (storage.format == JournalStorageFormat::V3
                    && stored_flags & JOURNAL_RECORD_BASE != 0)
                || (storage.format == JournalStorageFormat::V4 && stored_tag == 1);
            let frame = if legacy_snapshot {
                upgrade_legacy_snapshot_frame(&frame).unwrap_or(frame)
            } else {
                frame
            };

            if storage.format == JournalStorageFormat::V2 {
                last_seq = seq;
                valid_len += header_bytes as u64 + len as u64;
                loaded_bytes += len;
                loaded_decompressed_bytes += frame_decompressed_len(&frame).unwrap_or(len);
                let frame = migrate_legacy_encoded_frame(&Arc::new(frame));
                loaded.push((seq, frame));
                if loaded_bytes >= JOURNAL_LOAD_BATCH_BYTES
                    || loaded_decompressed_bytes >= JOURNAL_LOAD_BATCH_DECOMPRESSED_BYTES
                {
                    Self::classify_loaded_entries(&mut loaded, &mut journal);
                    loaded_bytes = 0;
                    loaded_decompressed_bytes = 0;
                }
                continue;
            }

            let frame = migrate_legacy_encoded_frame(&Arc::new(frame));
            let entry = if storage.format == JournalStorageFormat::V4 && stored_tag == 0 {
                Arc::new(JournalEntry::with_critical_action(
                    seq,
                    frame,
                    CriticalJournalAction::None,
                ))
            } else {
                let class = encoded_frame_replay_class(&frame);
                Arc::new(JournalEntry::with_replay_class(seq, frame, class))
            };
            let critical_action = entry.critical_action();
            if storage.format == JournalStorageFormat::V4
                && critical_journal_tag(critical_action) != stored_tag
            {
                break;
            }
            let expected_archive_flags = match critical_action {
                CriticalJournalAction::TrackBase => JOURNAL_RECORD_BASE,
                CriticalJournalAction::Track(_) => JOURNAL_RECORD_CRITICAL,
                CriticalJournalAction::Clear(_) | CriticalJournalAction::None => 0,
            };
            if stored_flags & (JOURNAL_RECORD_CRITICAL | JOURNAL_RECORD_BASE)
                != expected_archive_flags
            {
                break;
            }
            last_seq = seq;
            valid_len += header_bytes as u64 + len as u64;
            let replaces_state = critical_action == CriticalJournalAction::TrackBase;
            journal.push_record_in_memory(
                entry,
                replaces_state,
                critical_action,
                stored_flags & JOURNAL_RECORD_ORDINARY != 0,
            );
        }
        drop(reader);
        Self::classify_loaded_entries(&mut loaded, &mut journal);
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
            let records = journal.retained_records();
            if let Some(storage) = &mut journal.storage {
                storage.compact(&records)?;
            }
        }
        Ok(journal)
    }

    fn retained_records(&self) -> Vec<JournalRecord> {
        let base_len = usize::from(self.base_entry.is_some());
        let mut retained =
            Vec::with_capacity(base_len + self.entries.len() + self.critical_entries.len());
        let base_seq = self.base_entry.as_ref().map(|base| base.seq);
        if let Some(base) = &self.base_entry {
            let mut flags = JOURNAL_RECORD_BASE;
            if self
                .entries
                .binary_search_by_key(&base.seq, |entry| entry.seq)
                .is_ok()
            {
                flags |= JOURNAL_RECORD_ORDINARY;
            }
            retained.push(JournalRecord {
                entry: Arc::clone(base),
                flags,
            });
        }
        let mut critical = self.critical_entries.iter().peekable();
        for entry in &self.entries {
            if Some(entry.seq) == base_seq {
                continue;
            }
            while let Some(next) = critical.next_if(|critical| critical.entry.seq < entry.seq) {
                retained.push(JournalRecord {
                    entry: Arc::clone(&next.entry),
                    flags: JOURNAL_RECORD_CRITICAL,
                });
            }
            let duplicated_critical = critical
                .peek()
                .is_some_and(|critical| critical.entry.seq == entry.seq);
            if duplicated_critical {
                critical.next();
            }
            let mut flags = JOURNAL_RECORD_ORDINARY;
            if duplicated_critical {
                flags |= JOURNAL_RECORD_CRITICAL;
            }
            retained.push(JournalRecord {
                entry: Arc::clone(entry),
                flags,
            });
        }
        retained.extend(critical.map(|critical| JournalRecord {
            entry: Arc::clone(&critical.entry),
            flags: JOURNAL_RECORD_CRITICAL,
        }));
        retained
    }

    fn retained_entries(&self) -> Vec<Arc<JournalEntry>> {
        self.retained_records()
            .into_iter()
            .map(|record| record.entry)
            .collect()
    }

    fn push_in_memory(
        &mut self,
        entry: Arc<JournalEntry>,
        replaces_state: bool,
        critical_action: CriticalJournalAction,
    ) {
        self.push_record_in_memory(entry, replaces_state, critical_action, true);
    }

    fn push_record_in_memory(
        &mut self,
        entry: Arc<JournalEntry>,
        replaces_state: bool,
        critical_action: CriticalJournalAction,
        ordinary: bool,
    ) {
        if replaces_state {
            self.entries.clear();
            self.base_entry = None;
            self.base_overflowed = false;
            self.critical_entries.clear();
            self.critical_bytes = 0;
            self.critical_overflowed = false;
            self.bytes = 0;
        }
        match critical_action {
            CriticalJournalAction::TrackBase => {
                if entry.frame.len() <= JOURNAL_CRITICAL_BYTE_LIMIT {
                    self.base_entry = Some(Arc::clone(&entry));
                } else {
                    self.base_overflowed = true;
                }
            }
            CriticalJournalAction::Track(session) => {
                self.critical_bytes += entry.frame.len();
                self.critical_entries.push_back(CriticalJournalEntry {
                    entry: Arc::clone(&entry),
                    session,
                });
                while self.critical_entries.len() > MAX_PENDING_REQUESTS * 2
                    || (self.critical_bytes > JOURNAL_CRITICAL_BYTE_LIMIT
                        && self.critical_entries.len() > 1)
                {
                    if let Some(critical) = self.critical_entries.pop_front() {
                        self.critical_overflowed = true;
                        self.critical_bytes = self
                            .critical_bytes
                            .saturating_sub(critical.entry.frame.len());
                    }
                }
            }
            CriticalJournalAction::Clear(session) => {
                self.critical_entries
                    .retain(|critical| critical.session != session);
                self.critical_bytes = self
                    .critical_entries
                    .iter()
                    .map(|critical| critical.entry.frame.len())
                    .sum();
            }
            CriticalJournalAction::None => {}
        }
        if ordinary {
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
    }

    #[cfg(test)]
    fn push(&mut self, entry: Arc<JournalEntry>, replaces_state: bool) -> Result<()> {
        self.push_with_flush(entry, replaces_state, false, CriticalJournalAction::None)
    }

    fn push_with_flush(
        &mut self,
        entry: Arc<JournalEntry>,
        replaces_state: bool,
        flush: bool,
        critical_action: CriticalJournalAction,
    ) -> Result<()> {
        if replaces_state && let Some(storage) = &mut self.storage {
            storage.clear()?;
        }
        if let Some(storage) = &mut self.storage {
            let archive_flags = match critical_action {
                CriticalJournalAction::TrackBase => JOURNAL_RECORD_BASE,
                CriticalJournalAction::Track(_) => JOURNAL_RECORD_CRITICAL,
                CriticalJournalAction::Clear(_) | CriticalJournalAction::None => 0,
            };
            storage.append(
                entry.seq,
                &entry.frame,
                JOURNAL_RECORD_ORDINARY | archive_flags,
                critical_action,
            )?;
            if replaces_state || flush {
                storage.flush()?;
            }
        }
        self.push_in_memory(entry, replaces_state, critical_action);
        if self
            .storage
            .as_ref()
            .is_some_and(|storage| storage.len > JOURNAL_COMPACT_BYTES)
        {
            let records = self.retained_records();
            if let Some(storage) = &mut self.storage {
                storage.compact(&records)?;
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

    fn is_snapshot_entry(entry: &JournalEntry) -> bool {
        matches!(
            entry.replay_class(),
            ReplayClass::Critical(CriticalJournalAction::TrackBase)
        )
    }

    fn starts_with_snapshot(&self) -> bool {
        self.entries
            .front()
            .is_some_and(|entry| Self::is_snapshot_entry(entry))
    }

    fn replayable_entries(&self) -> Vec<Arc<JournalEntry>> {
        if self.critical_entries.is_empty() || self.base_overflowed {
            return self.entries.iter().cloned().collect();
        }
        self.retained_entries()
    }

    fn replay(&self, after_seq: Option<u64>) -> Vec<Arc<JournalEntry>> {
        let Some(after_seq) = after_seq else {
            return compact_replay(self.replayable_entries());
        };
        let contiguous = self
            .entries
            .front()
            .is_some_and(|first| first.seq <= after_seq.saturating_add(1));
        if !contiguous {
            return compact_replay(self.replayable_entries());
        }
        compact_replay(
            self.entries
                .iter()
                .filter(|entry| entry.seq > after_seq)
                .cloned()
                .collect(),
        )
    }

    fn latest_seq(&self) -> u64 {
        self.entries.back().map_or(0, |entry| entry.seq)
    }
}

fn critical_recovery_entries(journal: &Journal) -> Vec<Arc<JournalEntry>> {
    if journal.critical_overflowed {
        return journal.retained_entries();
    }
    journal
        .critical_entries
        .iter()
        .map(|critical| Arc::clone(&critical.entry))
        .collect()
}

fn replay_request_resolver(journal: &Journal) -> RequestResolver {
    let mut resolver = RequestResolver::default();
    for entry in critical_recovery_entries(journal) {
        match entry.replay_class() {
            ReplayClass::Critical(CriticalJournalAction::Track(_)) => {
                if let Ok(EngineServerFrame::Event { event, .. }) =
                    decode_encoded_frame::<EngineServerFrame>(&entry.frame)
                {
                    resolver.track_event(&event);
                }
            }
            ReplayClass::Critical(CriticalJournalAction::Clear(session)) => {
                resolver.clear_session(session);
            }
            _ => {}
        }
    }
    resolver
}

fn replay_open_request_frames(journal: &Journal) -> Vec<Arc<JournalEntry>> {
    let mut pending: HashMap<(SessionId, RequestId), (u64, Arc<JournalEntry>)> = HashMap::new();
    for entry in critical_recovery_entries(journal) {
        if let ReplayClass::Critical(CriticalJournalAction::Clear(session)) = entry.replay_class() {
            pending.retain(|(pending_session, _), _| *pending_session != session);
            continue;
        }
        let entry = &entry;
        if !matches!(
            entry.replay_class(),
            ReplayClass::Critical(CriticalJournalAction::Track(_))
        ) {
            continue;
        }
        let Ok(EngineServerFrame::Event { event, .. }) =
            decode_encoded_frame::<EngineServerFrame>(&entry.frame)
        else {
            continue;
        };
        let EngineEvent::Agent { session, event } = &event else {
            continue;
        };
        match event {
            AgentEvent::PermissionRequest { id, .. } | AgentEvent::QuestionRequest { id, .. } => {
                pending.insert((*session, id.clone()), (entry.seq, Arc::clone(entry)));
            }
            AgentEvent::PermissionResolved { id, .. } | AgentEvent::QuestionResolved { id, .. } => {
                pending.remove(&(*session, id.clone()));
            }
            _ => {}
        }
    }
    let mut pending: Vec<_> = pending.into_values().collect();
    pending.sort_by_key(|(seq, _)| *seq);
    pending.into_iter().map(|(_, entry)| entry).collect()
}

fn executable_in_path(binary: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| {
            let executable = directory.join(binary);
            executable.is_file() || directory.join(format!("{binary}.exe")).is_file()
        })
    })
}

#[cfg(any(unix, test))]
fn normalized_load_average(one_minute: f64, cpus: usize) -> Option<f32> {
    if !one_minute.is_finite() || one_minute < 0.0 || cpus == 0 {
        return None;
    }
    Some(((one_minute / cpus as f64) as f32).clamp(0.0, 1.0))
}

fn memory_sample(total: u64, available: u64) -> Option<(u64, f32)> {
    if total == 0 {
        return None;
    }
    let used = 1.0 - (available as f32 / total as f32);
    Some((available, used.clamp(0.0, 1.0)))
}

fn installed_providers() -> Vec<String> {
    let mut providers: Vec<_> = ProviderId::ALL
        .into_iter()
        .filter(|provider| {
            provider
                .cli_binaries()
                .iter()
                .any(|binary| executable_in_path(binary))
        })
        .map(|provider| provider.slug().to_owned())
        .collect();
    providers.sort();
    providers.dedup();
    providers
}

fn advertised_provider_slugs<'a>(
    accounts: impl Iterator<Item = &'a Account>,
    installed: &HashSet<String>,
    usage: &HashMap<AccountId, UsageState>,
) -> Vec<String> {
    let mut providers: Vec<_> = accounts
        .filter(|account| installed.contains(account.provider.slug()))
        .filter(|account| !matches!(usage.get(&account.id), Some(UsageState::SignedOut)))
        .map(|account| account.provider.slug().to_owned())
        .collect();
    providers.sort();
    providers.dedup();
    providers
}

fn default_max_concurrency() -> usize {
    std::thread::available_parallelism()
        .map(|parallelism| parallelism.get().saturating_mul(4))
        .unwrap_or(4)
}

fn local_capabilities() -> NodeCapabilities {
    NodeCapabilities {
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        tags: Vec::new(),
        repositories: Vec::new(),
        providers: Vec::new(),
        max_concurrency: default_max_concurrency(),
    }
}

#[cfg(target_os = "linux")]
fn system_cpu_load() -> Option<f32> {
    let load = std::fs::read_to_string("/proc/loadavg").ok()?;
    let one_minute = load.split_whitespace().next()?.parse::<f32>().ok()?;
    normalized_load_average(
        f64::from(one_minute),
        std::thread::available_parallelism()
            .map(|parallelism| parallelism.get())
            .unwrap_or(1),
    )
}

#[cfg(all(not(target_os = "linux"), target_family = "unix"))]
fn system_cpu_load() -> Option<f32> {
    let load = sysinfo::System::load_average().ok()?;
    normalized_load_average(
        load.one,
        std::thread::available_parallelism()
            .map(|parallelism| parallelism.get())
            .unwrap_or(1),
    )
}

#[cfg(not(target_family = "unix"))]
fn system_cpu_load() -> Option<f32> {
    None
}

#[cfg(target_os = "linux")]
fn system_memory() -> Option<(u64, f32)> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let value = |prefix: &str| {
        meminfo
            .lines()
            .find_map(|line| line.strip_prefix(prefix))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
    };
    let total = value("MemTotal:")?;
    let available = value("MemAvailable:")?;
    memory_sample(total, available).map(|(available, used)| (available.saturating_mul(1024), used))
}

#[cfg(not(target_os = "linux"))]
fn system_memory() -> Option<(u64, f32)> {
    let mut system = sysinfo::System::new().ok()?;
    system.refresh_memory();
    let total = system.total_memory();
    let available = system.available_memory();
    memory_sample(total, available)
}

/// Returns the repository path portion and whether it is namespaced on a git
/// hosting service rather than a machine-local path.
fn git_remote_path(url: &str) -> Option<(&str, bool)> {
    let url = url
        .trim()
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    if url.is_empty() {
        return None;
    }
    if let Some((scheme, rest)) = url.split_once("://") {
        let (_, path) = rest.split_once('/')?;
        return Some((path, !scheme.eq_ignore_ascii_case("file")));
    }
    if let Some((host, path)) = url.split_once(':') {
        let scp_like =
            host.len() > 1 && !host.contains('/') && !host.contains('\\') && !path.is_empty();
        if scp_like {
            return Some((path, true));
        }
    }
    Some((url, false))
}

fn repository_labels_from_remote_url(url: &str) -> BTreeSet<String> {
    let mut labels = BTreeSet::new();
    let Some((path, namespaced)) = git_remote_path(url) else {
        return labels;
    };
    let path = path
        .trim_matches('/')
        .strip_suffix(".git")
        .unwrap_or(path.trim_matches('/'));
    let segments: Vec<_> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let Some(basename) = segments.last() else {
        return labels;
    };
    labels.insert((*basename).to_owned());
    if namespaced && segments.len() > 1 {
        labels.insert(segments.join("/"));
        if segments.len() > 2 {
            labels.insert(segments[segments.len() - 2..].join("/"));
        }
    }
    labels
}

fn project_repository_labels(project: &Project) -> BTreeSet<String> {
    let mut labels = BTreeSet::new();
    if !project.name.trim().is_empty() {
        labels.insert(project.name.clone());
    }
    // Git resolves worktree and global settings, including URL rewrites.
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&project.root)
        .args(["remote", "-v"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(output) = output else {
        return labels;
    };
    if !output.status.success() {
        return labels;
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let _remote_name = fields.next();
        if let Some(url) = fields.next() {
            labels.extend(repository_labels_from_remote_url(url));
        }
    }
    labels
}

fn superseded_by_next(current: &EngineEvent, next: &EngineEvent) -> bool {
    match (current, next) {
        (
            EngineEvent::TokenUsage { session: first, .. },
            EngineEvent::TokenUsage {
                session: second, ..
            },
        )
        | (
            EngineEvent::SessionStatus { session: first, .. },
            EngineEvent::SessionStatus {
                session: second, ..
            },
        )
        | (
            EngineEvent::TurnQueue { session: first, .. },
            EngineEvent::TurnQueue {
                session: second, ..
            },
        )
        | (
            EngineEvent::SessionConfig { session: first, .. },
            EngineEvent::SessionConfig {
                session: second, ..
            },
        )
        | (
            EngineEvent::SessionGoal { session: first, .. },
            EngineEvent::SessionGoal {
                session: second, ..
            },
        )
        | (
            EngineEvent::PromptCommands { session: first, .. },
            EngineEvent::PromptCommands {
                session: second, ..
            },
        ) => first == second,
        (
            EngineEvent::Capabilities { account: first, .. },
            EngineEvent::Capabilities {
                account: second, ..
            },
        )
        | (
            EngineEvent::Usage { account: first, .. },
            EngineEvent::Usage {
                account: second, ..
            },
        )
        | (
            EngineEvent::TokenSpend { account: first, .. },
            EngineEvent::TokenSpend {
                account: second, ..
            },
        )
        | (
            EngineEvent::McpStatus { account: first, .. },
            EngineEvent::McpStatus {
                account: second, ..
            },
        ) => first == second,
        _ => false,
    }
}

fn delta_event(event: &EngineEvent) -> Option<(SessionId, bool, &str)> {
    match event {
        EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta(text),
        } => Some((*session, true, text)),
        EngineEvent::Agent {
            session,
            event: AgentEvent::ThoughtDelta(text),
        } => Some((*session, false, text)),
        _ => None,
    }
}

fn coalesce_delta_events(current: &mut EngineEvent, next: &EngineEvent) -> bool {
    let compatible = match (delta_event(current), delta_event(next)) {
        (Some((session, kind, text)), Some((next_session, next_kind, next_text))) => {
            session == next_session
                && kind == next_kind
                && text.len().saturating_add(next_text.len()) <= 64 * 1024
        }
        _ => false,
    };
    if !compatible {
        return false;
    }
    let Some((_, _, next_text)) = delta_event(next) else {
        return false;
    };
    match current {
        EngineEvent::Agent {
            event: AgentEvent::TextDelta(text),
            ..
        } => text.push_str(next_text),
        EngineEvent::Agent {
            event: AgentEvent::ThoughtDelta(text),
            ..
        } => text.push_str(next_text),
        _ => return false,
    }
    true
}

// Settlements acknowledge client-generated ids that never became visible queue state. When a
// compacted batch becomes a full state, emit those ids separately so originators can release
// optimistic payload state. Transient enqueue/remove pairs inside the batch need the same
// treatment because their enqueue operations disappear from the compacted representation.
fn compact_turn_queue_batch_with_state(
    event: &EngineEvent,
    initial_entries: &[TurnQueueEntry],
) -> Vec<EngineEvent> {
    let EngineEvent::TurnQueueChanges { session, changes } = event else {
        return vec![event.clone()];
    };
    let mut entries = initial_entries.to_vec();
    apply_turn_queue_changes(&mut entries, changes);
    let initial_ids: HashSet<TurnQueueId> = initial_entries.iter().map(|entry| entry.id).collect();
    let final_ids: HashSet<TurnQueueId> = entries.iter().map(|entry| entry.id).collect();
    let full = EngineEvent::TurnQueue {
        session: *session,
        entries,
    };
    let mut acknowledged = HashSet::new();
    let acknowledgements: Vec<_> = changes
        .iter()
        .filter_map(|change| match change {
            TurnQueueChange::Settled { id }
                if !final_ids.contains(id) && acknowledged.insert(*id) =>
            {
                Some(TurnQueueChange::Settled { id: *id })
            }
            TurnQueueChange::Removed { id }
                if !initial_ids.contains(id)
                    && !final_ids.contains(id)
                    && acknowledged.insert(*id) =>
            {
                Some(TurnQueueChange::Settled { id: *id })
            }
            _ => None,
        })
        .collect();
    let settlement = (!acknowledgements.is_empty()).then_some(EngineEvent::TurnQueueChanges {
        session: *session,
        changes: acknowledgements,
    });
    let encoded_len = |event: &EngineEvent| {
        encode_frame(&EngineServerFrameRef::Event { seq: 0, event })
            .map_or(usize::MAX, |frame| frame.len())
    };
    let incremental_len = encoded_len(event);
    let full_len = encoded_len(&full).saturating_add(settlement.as_ref().map_or(0, encoded_len));
    if full_len < incremental_len {
        let mut events: Vec<_> = settlement.into_iter().collect();
        events.push(full);
        events
    } else {
        vec![event.clone()]
    }
}

fn append_coalesced_event(hub: &Hub, event: &EngineEvent) {
    let _order = hub.append_order.lock().unwrap();
    let compacted;
    let batch = if let EngineEvent::TurnQueueChanges { session, .. } = event {
        let initial = hub
            .turn_queues
            .read()
            .unwrap()
            .get(session)
            .cloned()
            .unwrap_or_default();
        compacted = compact_turn_queue_batch_with_state(event, &initial);
        compacted.as_slice()
    } else {
        std::slice::from_ref(event)
    };
    for event in batch {
        let snapshot = matches!(event, EngineEvent::Snapshot(_));
        let seq = hub.next_seq.fetch_add(1, Ordering::Relaxed);
        if let Err(error) = hub.append_event(seq, event) {
            eprintln!("could not encode remote engine event: {error}");
        }
        if !snapshot {
            continue;
        }
        let recovered = std::mem::take(&mut *hub.restart_requests.lock().unwrap());
        for frame in recovered {
            let Ok(EngineServerFrame::Event { event, .. }) =
                decode_encoded_frame::<EngineServerFrame>(&frame.frame)
            else {
                continue;
            };
            let EngineEvent::Agent { session, .. } = &event else {
                continue;
            };
            if !hub.sessions.read().unwrap().contains(session) {
                continue;
            }
            let seq = hub.next_seq.fetch_add(1, Ordering::Relaxed);
            if let Err(error) = hub.append_event(seq, &event) {
                eprintln!("could not replay recovered request event: {error}");
            }
        }
    }
}

fn coalesce_turn_queue_changes(current: &mut EngineEvent, next: &EngineEvent) -> bool {
    let EngineEvent::TurnQueueChanges {
        session,
        changes: current_changes,
    } = current
    else {
        return false;
    };
    let EngineEvent::TurnQueueChanges {
        session: next_session,
        changes,
    } = next
    else {
        return false;
    };
    if *session != *next_session
        || current_changes.len().saturating_add(changes.len()) > EVENT_COALESCE_LIMIT
    {
        return false;
    }
    current_changes.extend(changes.iter().cloned());
    true
}

type PendingRequestKey = (SessionId, RequestId);

const MAX_PENDING_REQUESTS: usize = 4096;

fn request_token_hash(text: &str) -> u128 {
    xxhash_rust::xxh3::xxh3_128(text.as_bytes())
}

#[derive(Clone, Debug)]
enum PendingRequest {
    Permission { options: Box<[u128]> },
    Question { headers: Box<[u128]> },
    Resolved { broadcast: bool },
}

#[doc(hidden)]
#[derive(Default, Debug)]
pub struct RequestResolver {
    pending: HashMap<PendingRequestKey, PendingRequest>,
}

impl RequestResolver {
    fn make_room_for_request(&mut self, session: SessionId, request: &RequestId) {
        if self.pending.len() >= MAX_PENDING_REQUESTS
            && !self.pending.contains_key(&(session, request.clone()))
        {
            self.pending
                .retain(|_, pending| !matches!(pending, PendingRequest::Resolved { .. }));
        }
    }

    fn track_request(
        &mut self,
        session: SessionId,
        request: &RequestId,
        pending: impl FnOnce() -> PendingRequest,
    ) {
        self.make_room_for_request(session, request);
        if self.pending.len() < MAX_PENDING_REQUESTS
            || self.pending.contains_key(&(session, request.clone()))
        {
            self.pending
                .entry((session, request.clone()))
                .or_insert_with(pending);
        }
    }

    fn record_resolution(&mut self, session: SessionId, request: &RequestId) -> bool {
        self.make_room_for_request(session, request);
        let full = self.pending.len() >= MAX_PENDING_REQUESTS;
        match self.pending.entry((session, request.clone())) {
            Entry::Occupied(mut entry) => match entry.get_mut() {
                PendingRequest::Resolved { broadcast } => {
                    if *broadcast {
                        false
                    } else {
                        *broadcast = true;
                        true
                    }
                }
                pending => {
                    *pending = PendingRequest::Resolved { broadcast: true };
                    true
                }
            },
            Entry::Vacant(entry) => {
                if !full {
                    entry.insert(PendingRequest::Resolved { broadcast: true });
                }
                true
            }
        }
    }

    pub fn track_event(&mut self, event: &EngineEvent) -> bool {
        match event {
            EngineEvent::SessionRemoved(session)
            | EngineEvent::SessionReverted { session, .. }
            | EngineEvent::SessionCleared { session } => self.clear_session(*session),
            EngineEvent::SessionReplaced { old, .. } => self.clear_session(*old),
            _ => {}
        }
        let EngineEvent::Agent { session, event } = event else {
            return true;
        };
        match event {
            AgentEvent::PermissionRequest { id, options, .. } if !options.is_empty() => {
                self.track_request(*session, id, || PendingRequest::Permission {
                    options: options
                        .iter()
                        .map(|option| request_token_hash(&option.id))
                        .collect(),
                });
            }
            AgentEvent::QuestionRequest { id, questions, .. } if !questions.is_empty() => {
                self.track_request(*session, id, || PendingRequest::Question {
                    headers: questions
                        .iter()
                        .map(|question| request_token_hash(&question.header))
                        .collect(),
                });
            }
            AgentEvent::PermissionResolved { id, .. } | AgentEvent::QuestionResolved { id, .. } => {
                return self.record_resolution(*session, id);
            }
            AgentEvent::TurnEnded(_) | AgentEvent::Error(_) => {
                self.clear_session(*session);
            }
            _ => {}
        }
        true
    }

    pub fn accept_permission_response(
        &mut self,
        session: SessionId,
        request: &RequestId,
        option: &str,
    ) -> bool {
        let key = (session, request.clone());
        match self.pending.entry(key) {
            Entry::Occupied(mut entry)
                if !option.is_empty()
                    && matches!(
                        entry.get(),
                        PendingRequest::Permission { options }
                            if options.contains(&request_token_hash(option))
                    ) =>
            {
                entry.insert(PendingRequest::Resolved { broadcast: false });
                true
            }
            _ => false,
        }
    }

    pub fn accept_question_response(
        &mut self,
        session: SessionId,
        request: &RequestId,
        answers: &[(String, String)],
    ) -> bool {
        let key = (session, request.clone());
        match self.pending.entry(key) {
            Entry::Occupied(mut entry)
                if match entry.get() {
                    PendingRequest::Question { headers } => {
                        answers.len() == headers.len()
                            && answers.iter().all(|(header, answer)| {
                                headers.contains(&request_token_hash(header))
                                    && !answer.trim().is_empty()
                                    && answers.iter().filter(|(other, _)| other == header).count()
                                        == 1
                            })
                    }
                    _ => false,
                } =>
            {
                entry.insert(PendingRequest::Resolved { broadcast: false });
                true
            }
            _ => false,
        }
    }

    pub fn pending_len(&self) -> usize {
        self.pending
            .values()
            .filter(|pending| !matches!(pending, PendingRequest::Resolved { .. }))
            .count()
    }

    fn clear_session(&mut self, session: SessionId) {
        self.pending
            .retain(|(pending_session, _), _| *pending_session != session);
    }
}

struct Hub {
    token: String,
    node: NodeId,
    node_name: String,
    epoch: u64,
    next_seq: AtomicU64,
    session_summary_version: AtomicU64,
    append_order: Mutex<()>,
    journal: RwLock<Journal>,
    broadcast: broadcast::Sender<u64>,
    commands: mpsc::UnboundedSender<EngineCommand>,
    processed_commands: RwLock<HashMap<String, u64>>,
    pending_requests: RwLock<RequestResolver>,
    restart_requests: Mutex<Vec<Arc<JournalEntry>>>,
    capabilities: RwLock<NodeCapabilities>,
    session_status: RwLock<HashMap<SessionId, SessionStatus>>,
    session_configs: RwLock<HashMap<SessionId, SessionConfig>>,
    turn_queues: RwLock<HashMap<SessionId, Vec<TurnQueueEntry>>>,
    archive_order: RwLock<Vec<SessionId>>,
    sessions: RwLock<HashSet<SessionId>>,
    session_meta: RwLock<HashMap<SessionId, SessionMeta>>,
    session_native: RwLock<HashMap<SessionId, String>>,
    pending_handoffs: RwLock<HashMap<SessionId, String>>,
    active_handoffs: RwLock<HashSet<SessionId>>,
    peers: RwLock<HashMap<String, DaemonPeer>>,
    accounts: RwLock<HashMap<AccountId, hl_core::Account>>,
    account_capabilities: RwLock<HashMap<AccountId, hl_core::Capabilities>>,
    usage: RwLock<HashMap<AccountId, UsageState>>,
    projects: RwLock<HashMap<ProjectId, hl_core::Project>>,
    workspace: RwLock<Option<ProjectId>>,
    snapshot_ready: AtomicBool,
    shutdown: Notify,
    stopped: AtomicBool,
}

impl Hub {
    fn append_ordered_event(&self, event: &EngineEvent) -> Result<()> {
        let _order = self.append_order.lock().unwrap();
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        self.append_event(seq, event)
    }

    fn track_request_event(&self, event: &EngineEvent) -> bool {
        self.pending_requests.write().unwrap().track_event(event)
    }

    fn accept_permission_response(
        &self,
        session: SessionId,
        request: &RequestId,
        option: &str,
    ) -> bool {
        self.pending_requests
            .write()
            .unwrap()
            .accept_permission_response(session, request, option)
    }

    fn accept_question_response(
        &self,
        session: SessionId,
        request: &RequestId,
        answers: &[(String, String)],
    ) -> bool {
        self.pending_requests
            .write()
            .unwrap()
            .accept_question_response(session, request, answers)
    }

    fn append_event(&self, seq: u64, event: &EngineEvent) -> Result<()> {
        if !self.track_request_event(event) {
            return Ok(());
        }
        if matches!(
            event,
            EngineEvent::Snapshot(_)
                | EngineEvent::ProjectUpserted(_)
                | EngineEvent::ProjectRemoved(_)
                | EngineEvent::SessionUpserted(_)
                | EngineEvent::SessionRemoved(_)
                | EngineEvent::SessionReplaced { .. }
                | EngineEvent::SessionReverted { .. }
                | EngineEvent::SessionCleared { .. }
                | EngineEvent::SessionStatus { .. }
        ) {
            self.session_summary_version.fetch_add(1, Ordering::Relaxed);
        }
        match event {
            EngineEvent::Snapshot(snapshot) => {
                *self.sessions.write().unwrap() =
                    snapshot.sessions.iter().map(|session| session.id).collect();
                *self.session_meta.write().unwrap() = snapshot
                    .sessions
                    .iter()
                    .map(|session| (session.id, session.clone()))
                    .collect();
                *self.accounts.write().unwrap() = snapshot
                    .accounts
                    .iter()
                    .map(|account| (account.id, account.clone()))
                    .collect();
                *self.account_capabilities.write().unwrap() =
                    snapshot.capabilities.iter().cloned().collect();
                *self.projects.write().unwrap() = snapshot
                    .projects
                    .iter()
                    .map(|project| (project.id, project.clone()))
                    .collect();
                *self.usage.write().unwrap() = snapshot.usage.iter().cloned().collect();
                *self.turn_queues.write().unwrap() = snapshot.turn_queues.iter().cloned().collect();
                *self.session_configs.write().unwrap() = snapshot.configs.iter().cloned().collect();
                *self.archive_order.write().unwrap() = snapshot.archive_order.clone();
                *self.workspace.write().unwrap() = snapshot.workspace;
                self.snapshot_ready.store(true, Ordering::Relaxed);
                self.refresh_capabilities();
            }
            EngineEvent::AccountUpserted(account) => {
                self.accounts
                    .write()
                    .unwrap()
                    .insert(account.id, account.clone());
                self.refresh_providers();
            }
            EngineEvent::AccountRemoved(account) => {
                self.accounts.write().unwrap().remove(account);
                self.account_capabilities.write().unwrap().remove(account);
                self.usage.write().unwrap().remove(account);
                self.refresh_providers();
            }
            EngineEvent::ProjectUpserted(project) => {
                self.projects
                    .write()
                    .unwrap()
                    .insert(project.id, project.clone());
                self.refresh_capabilities();
            }
            EngineEvent::ProjectRemoved(project) => {
                self.projects.write().unwrap().remove(project);
                self.refresh_capabilities();
            }
            EngineEvent::Capabilities {
                account,
                capabilities,
            } => {
                self.account_capabilities
                    .write()
                    .unwrap()
                    .insert(*account, capabilities.clone());
            }
            EngineEvent::Usage { account, state } => {
                let previous = self.usage.write().unwrap().insert(*account, state.clone());
                if matches!(state, UsageState::SignedOut)
                    || matches!(previous, Some(UsageState::SignedOut))
                {
                    self.refresh_providers();
                }
            }
            EngineEvent::SessionUpserted(session) => {
                self.sessions.write().unwrap().insert(session.id);
                self.session_meta
                    .write()
                    .unwrap()
                    .insert(session.id, session.clone());
            }
            EngineEvent::ArchiveOrder { sessions } => {
                *self.archive_order.write().unwrap() = sessions.clone();
            }
            EngineEvent::SessionBound {
                session, native_id, ..
            } => {
                self.session_native
                    .write()
                    .unwrap()
                    .insert(*session, native_id.clone());
            }
            EngineEvent::SessionStatus { session, status } => {
                self.session_status
                    .write()
                    .unwrap()
                    .insert(*session, *status);
            }
            EngineEvent::SessionConfig { session, config } => {
                self.session_configs
                    .write()
                    .unwrap()
                    .insert(*session, config.clone());
            }
            EngineEvent::TurnQueue { session, entries } => {
                if entries.is_empty() {
                    self.turn_queues.write().unwrap().remove(session);
                } else {
                    self.turn_queues
                        .write()
                        .unwrap()
                        .insert(*session, entries.clone());
                }
            }
            EngineEvent::TurnQueueChanges { session, changes } => {
                let mut queues = self.turn_queues.write().unwrap();
                let empty = {
                    let entries = queues.entry(*session).or_default();
                    apply_turn_queue_changes(entries, changes);
                    entries.is_empty()
                };
                if empty {
                    queues.remove(session);
                }
            }
            EngineEvent::TurnQueueCancelled { session, .. } => {
                self.turn_queues.write().unwrap().remove(session);
            }
            EngineEvent::SessionRemoved(session) => {
                self.session_status.write().unwrap().remove(session);
                self.session_configs.write().unwrap().remove(session);
                self.turn_queues.write().unwrap().remove(session);
                self.sessions.write().unwrap().remove(session);
                self.session_meta.write().unwrap().remove(session);
                self.session_native.write().unwrap().remove(session);
                self.pending_handoffs.write().unwrap().remove(session);
                self.pending_requests
                    .write()
                    .unwrap()
                    .clear_session(*session);
                self.archive_order
                    .write()
                    .unwrap()
                    .retain(|known| known != session);
            }
            EngineEvent::SessionReplaced { old, new } => {
                let mut statuses = self.session_status.write().unwrap();
                if statuses.remove(old).is_some() {
                    statuses.insert(new.id, SessionStatus::Idle);
                }
                drop(statuses);
                let mut sessions = self.sessions.write().unwrap();
                sessions.remove(old);
                sessions.insert(new.id);
                drop(sessions);
                let mut metas = self.session_meta.write().unwrap();
                metas.remove(old);
                metas.insert(new.id, new.clone());
                self.session_native.write().unwrap().remove(old);
                let mut queues = self.turn_queues.write().unwrap();
                if let Some(entries) = queues.remove(old) {
                    queues.insert(new.id, entries);
                }
                drop(queues);
                let mut configs = self.session_configs.write().unwrap();
                if let Some(config) = configs.remove(old) {
                    configs.insert(new.id, config);
                }
                drop(configs);
                self.pending_handoffs.write().unwrap().remove(old);
                self.pending_requests.write().unwrap().clear_session(*old);
                let mut order = self.archive_order.write().unwrap();
                if new.archived {
                    if let Some(position) = order.iter().position(|known| known == old) {
                        order[position] = new.id;
                    }
                    let mut seen = HashSet::new();
                    order.retain(|known| seen.insert(*known));
                } else {
                    order.retain(|known| known != old);
                }
            }
            _ => {}
        }
        let frame = Arc::new(encode_frame(&EngineServerFrameRef::Event { seq, event })?);
        let entry = Arc::new(JournalEntry::with_replay_class(
            seq,
            frame,
            replay_class(event),
        ));
        self.journal.write().unwrap().push_with_flush(
            entry,
            matches!(event, EngineEvent::Snapshot(_)),
            requires_immediate_journal_flush(event),
            critical_journal_action(event),
        )?;
        let _ = self.broadcast.send(seq);
        Ok(())
    }

    fn session_summaries(&self) -> Vec<NodeSessionSummary> {
        const SUMMARY_LIMIT: usize = 64;

        let selected = {
            let metas = self.session_meta.read().unwrap();
            let summary = |session: &SessionMeta| {
                (
                    session.id,
                    session.project,
                    session.title.clone(),
                    session.updated_at,
                )
            };
            let mut selected: Vec<_> = if metas.len() <= SUMMARY_LIMIT {
                metas
                    .values()
                    .filter(|session| !session.archived)
                    .map(summary)
                    .collect()
            } else {
                let mut newest = BinaryHeap::with_capacity(SUMMARY_LIMIT + 1);
                for session in metas.values().filter(|session| !session.archived) {
                    newest.push((
                        std::cmp::Reverse((session.updated_at, session.id)),
                        session.id,
                    ));
                    if newest.len() > SUMMARY_LIMIT {
                        newest.pop();
                    }
                }
                newest
                    .into_iter()
                    .filter_map(|(_, id)| metas.get(&id).map(summary))
                    .collect()
            };
            selected.sort_by_key(|session| std::cmp::Reverse(session.3));
            selected
        };
        let statuses = self.session_status.read().unwrap();
        let projects = self.projects.read().unwrap();
        selected
            .into_iter()
            .map(|(session, project, title, updated_at)| NodeSessionSummary {
                session,
                project,
                project_name: projects
                    .get(&project)
                    .map(|project| project.name.clone())
                    .unwrap_or_else(|| "unknown".into()),
                title,
                status: statuses
                    .get(&session)
                    .copied()
                    .unwrap_or(SessionStatus::Idle),
                updated_at,
            })
            .collect()
    }

    fn refresh_providers(&self) {
        let installed: HashSet<_> = installed_providers().into_iter().collect();
        let usage = self.usage.read().unwrap().clone();
        let providers =
            advertised_provider_slugs(self.accounts.read().unwrap().values(), &installed, &usage);
        self.capabilities.write().unwrap().providers = providers;
    }

    fn refresh_capabilities(&self) {
        self.refresh_providers();
        let projects: Vec<_> = self.projects.read().unwrap().values().cloned().collect();
        let mut repositories: Vec<_> = projects
            .iter()
            .flat_map(project_repository_labels)
            .collect();
        repositories.sort();
        repositories.dedup();
        self.capabilities.write().unwrap().repositories = repositories;
    }

    fn load(&self) -> NodeLoad {
        let active_turns = self
            .session_status
            .read()
            .unwrap()
            .values()
            .filter(|status| {
                matches!(
                    status,
                    SessionStatus::Running | SessionStatus::WaitingPermission
                )
            })
            .count();
        let accounts = self.accounts.read().unwrap().clone();
        let usage = self.usage.read().unwrap().clone();
        let mut provider_headroom = std::collections::BTreeMap::new();
        let mut account_statuses = Vec::new();
        for account in accounts.into_values() {
            let provider = account.provider.slug().to_owned();
            let account_usage = usage.get(&account.id);
            if matches!(account_usage, Some(UsageState::SignedOut)) {
                continue;
            }
            let headroom = account_usage.and_then(UsageState::quota_headroom_pct);
            account_statuses.push(hl_core::NodeAccountStatus {
                slug: account.slug(),
                provider: provider.clone(),
                quota_headroom_pct: headroom,
            });
            if let Some(headroom) = headroom {
                provider_headroom
                    .entry(provider)
                    .and_modify(|existing: &mut f32| *existing = existing.max(headroom))
                    .or_insert(headroom);
            }
        }
        account_statuses.sort_by(|left, right| left.slug.cmp(&right.slug));
        let (memory_available_bytes, memory_load) = system_memory().unzip();
        NodeLoad {
            active_turns,
            sessions: self.sessions.read().unwrap().len(),
            cpu_load: system_cpu_load(),
            memory_available_bytes,
            memory_load,
            provider_headroom,
            accounts: account_statuses,
        }
    }

    fn snapshot(&self) -> hl_core::Snapshot {
        let mut accounts: Vec<_> = self.accounts.read().unwrap().values().cloned().collect();
        accounts.sort_by_key(|account| account.id);
        let mut projects: Vec<_> = self.projects.read().unwrap().values().cloned().collect();
        projects.sort_by_key(|project| project.id);
        let mut sessions: Vec<_> = self
            .session_meta
            .read()
            .unwrap()
            .values()
            .cloned()
            .collect();
        sessions.sort_by_key(|session| session.id);
        let mut usage: Vec<_> = self
            .usage
            .read()
            .unwrap()
            .iter()
            .map(|(account, state)| (*account, state.clone()))
            .collect();
        usage.sort_by_key(|(account, _)| *account);
        let mut capabilities: Vec<_> = self
            .account_capabilities
            .read()
            .unwrap()
            .iter()
            .map(|(account, capabilities)| (*account, capabilities.clone()))
            .collect();
        capabilities.sort_by_key(|(account, _)| *account);
        let mut turn_queues: Vec<_> = self
            .turn_queues
            .read()
            .unwrap()
            .iter()
            .map(|(session, entries)| (*session, entries.clone()))
            .collect();
        turn_queues.sort_by_key(|(session, _)| *session);
        let mut configs: Vec<_> = self
            .session_configs
            .read()
            .unwrap()
            .iter()
            .map(|(session, config)| (*session, config.clone()))
            .collect();
        configs.sort_by_key(|(session, _)| *session);
        hl_core::Snapshot {
            accounts,
            projects,
            sessions,
            usage,
            capabilities,
            turn_queues,
            workspace: *self.workspace.read().unwrap(),
            configs,
            archive_order: self.archive_order.read().unwrap().clone(),
        }
    }

    fn replay(&self, after_seq: Option<u64>) -> Result<(u64, Vec<Arc<JournalEntry>>)> {
        let journal = self.journal.read().unwrap();
        let journal_reset = after_seq.is_some_and(|after_seq| after_seq > journal.latest_seq());
        let effective_after = if journal_reset { None } else { after_seq };
        let mut replay = compact_incremental_queue_replay(
            journal.replay(effective_after),
            &self.turn_queues.read().unwrap(),
        )?;
        let snapshot_ready = self.snapshot_ready.load(Ordering::Relaxed);
        let pinned_base_seq = journal
            .base_entry
            .as_ref()
            .map(|base| base.seq)
            .filter(|seq| {
                snapshot_ready
                    && journal.get(*seq).is_none()
                    && replay
                        .first()
                        .is_some_and(|entry| entry.seq == *seq && Journal::is_snapshot_entry(entry))
            });
        if pinned_base_seq.is_some() {
            replay.remove(0);
        }
        let replay_starts_with_snapshot = replay
            .first()
            .is_some_and(|entry| Journal::is_snapshot_entry(entry));
        let missing_state_base = pinned_base_seq.is_some()
            || (snapshot_ready
                && !replay_starts_with_snapshot
                && match effective_after {
                    Some(after_seq) => journal
                        .entries
                        .front()
                        .is_some_and(|first| first.seq > after_seq.saturating_add(1)),
                    None => !journal.entries.is_empty() && !journal.starts_with_snapshot(),
                });
        if missing_state_base {
            let first_seq = pinned_base_seq.unwrap_or_else(|| {
                effective_after.map_or(1, |after_seq| after_seq.saturating_add(1).max(1))
            });
            let mut recovery = vec![EngineEvent::Snapshot(self.snapshot())];
            let mut statuses: Vec<_> = self
                .session_status
                .read()
                .unwrap()
                .iter()
                .filter(|(_, status)| **status != SessionStatus::Idle)
                .map(|(session, status)| (*session, *status))
                .collect();
            statuses.sort_by_key(|(session, _)| *session);
            recovery.extend(
                statuses
                    .into_iter()
                    .map(|(session, status)| EngineEvent::SessionStatus { session, status }),
            );
            let available = replay
                .first()
                .map(|first| first.seq.saturating_sub(first_seq) as usize)
                .unwrap_or(1)
                .max(1);
            recovery.truncate(available);
            let mut recovered = Vec::with_capacity(recovery.len());
            for (offset, event) in recovery.into_iter().enumerate() {
                let seq = first_seq.saturating_add(offset as u64);
                let frame = Arc::new(encode_frame(&EngineServerFrameRef::Event {
                    seq,
                    event: &event,
                })?);
                recovered.push(Arc::new(JournalEntry::new(seq, frame)));
            }
            recovered.extend(replay);
            replay = recovered;
        }
        Ok((journal.latest_seq(), replay))
    }
}

#[derive(Clone, Default)]
enum MuxProxyMode {
    #[default]
    Disabled,
    Auto,
    Fixed(String),
}

#[derive(Default)]
struct RemoteServerExtras {
    journal_path: Option<PathBuf>,
    peers: Vec<DaemonPeer>,
    node_tags: Vec<String>,
    max_concurrency: Option<usize>,
    mux_proxy: MuxProxyMode,
}

struct MuxProxyTarget {
    endpoint: String,
    token: Option<String>,
}

fn discover_mux_proxy_target(daemon_root: Option<&Path>) -> MuxProxyTarget {
    let file = daemon_root
        .and_then(Path::parent)
        .map(|data| data.join("mux").join("server.json"))
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let endpoint = file
        .as_ref()
        .and_then(|file| file.get("endpoint"))
        .and_then(serde_json::Value::as_str)
        .map(|endpoint| {
            endpoint
                .strip_prefix("tcp://")
                .unwrap_or(endpoint)
                .to_owned()
        })
        .filter(|endpoint| {
            !endpoint.is_empty() && !endpoint.bytes().any(|byte| byte.is_ascii_whitespace())
        })
        .unwrap_or_else(|| DEFAULT_MUX_PROXY_ADDRESS.to_owned());
    let token = file
        .as_ref()
        .and_then(|file| file.get("token"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    MuxProxyTarget { endpoint, token }
}

pub async fn serve_remote_engine(
    listener: TcpListener,
    token: String,
    node: NodeId,
    node_name: String,
    engine: EngineHandle,
) -> Result<()> {
    serve_remote_engine_inner(
        listener,
        token,
        node,
        node_name,
        engine,
        RemoteServerExtras::default(),
    )
    .await
}

async fn serve_remote_engine_inner(
    listener: TcpListener,
    token: String,
    node: NodeId,
    node_name: String,
    engine: EngineHandle,
    extras: RemoteServerExtras,
) -> Result<()> {
    let peers_root = extras
        .journal_path
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let journal = if let Some(path) = extras.journal_path {
        Journal::load(&path)?
    } else {
        Journal::default()
    };
    let next_seq = journal.latest_seq().saturating_add(1).max(1);
    let pending_requests = replay_request_resolver(&journal);
    let restart_requests = replay_open_request_frames(&journal);
    let mut capabilities = NodeCapabilities {
        tags: extras.node_tags,
        ..local_capabilities()
    };
    if let Some(max_concurrency) = extras.max_concurrency {
        capabilities.max_concurrency = max_concurrency;
    }
    let (broadcast, _) = broadcast::channel(CLIENT_QUEUE);
    let hub = Arc::new(Hub {
        token,
        node,
        node_name,
        epoch: uuid::Uuid::new_v4().as_u128() as u64,
        next_seq: AtomicU64::new(next_seq),
        session_summary_version: AtomicU64::new(0),
        append_order: Mutex::new(()),
        journal: RwLock::new(journal),
        broadcast,
        commands: engine.commands.clone(),
        processed_commands: RwLock::new(HashMap::new()),
        pending_requests: RwLock::new(pending_requests),
        restart_requests: Mutex::new(restart_requests),
        capabilities: RwLock::new(capabilities),
        session_status: RwLock::new(HashMap::new()),
        session_configs: RwLock::new(HashMap::new()),
        turn_queues: RwLock::new(HashMap::new()),
        archive_order: RwLock::new(Vec::new()),
        sessions: RwLock::new(HashSet::new()),
        session_meta: RwLock::new(HashMap::new()),
        session_native: RwLock::new(HashMap::new()),
        pending_handoffs: RwLock::new(HashMap::new()),
        active_handoffs: RwLock::new(HashSet::new()),
        peers: RwLock::new(
            extras
                .peers
                .iter()
                .map(|peer| (peer.name.clone(), peer.clone()))
                .collect(),
        ),
        accounts: RwLock::new(HashMap::new()),
        account_capabilities: RwLock::new(HashMap::new()),
        usage: RwLock::new(HashMap::new()),
        projects: RwLock::new(HashMap::new()),
        workspace: RwLock::new(None),
        snapshot_ready: AtomicBool::new(false),
        shutdown: Notify::new(),
        stopped: AtomicBool::new(false),
    });
    let forward_hub = Arc::clone(&hub);
    tokio::spawn(async move {
        let mut events = engine.events;
        while let Some(mut event) = events.recv().await {
            let mut drained = 0_usize;
            while drained < EVENT_COALESCE_LIMIT {
                let Ok(next) = events.try_recv() else {
                    break;
                };
                drained += 1;
                if superseded_by_next(&event, &next) {
                    event = next;
                    continue;
                }
                if coalesce_turn_queue_changes(&mut event, &next)
                    || coalesce_delta_events(&mut event, &next)
                {
                    continue;
                }
                append_coalesced_event(&forward_hub, &event);
                event = next;
            }
            append_coalesced_event(&forward_hub, &event);
        }
    });
    spawn_peer_manager(&hub, extras.peers, peers_root.as_deref());
    spawn_pending_handoff_manager(&hub);
    let extras_mux_proxy = extras.mux_proxy;
    let mux_proxy_root = peers_root.clone();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (mut stream, _) = match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        eprintln!("remote daemon accept error: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let hub = Arc::clone(&hub);
                let mux_proxy = match &extras_mux_proxy {
                    MuxProxyMode::Disabled => None,
                    MuxProxyMode::Auto => {
                        Some(discover_mux_proxy_target(mux_proxy_root.as_deref()))
                    }
                    MuxProxyMode::Fixed(endpoint) => Some(MuxProxyTarget {
                        endpoint: endpoint.clone(),
                        token: None,
                    }),
                };
                tokio::spawn(async move {
                    let result = async {
                        let first = tokio::time::timeout(
                            CONNECT_TIMEOUT,
                            read_multiplexed_first_frame(&mut stream),
                        )
                        .await?.map_err(eyre::Error::msg)?;
                        if first.kind == MUX_FRAME_HELLO
                            && let Some(mux_endpoint) = mux_proxy
                        {
                            return proxy_mux_connection(
                                stream,
                                first.wire,
                                mux_endpoint,
                                &hub.token,
                            )
                            .await;
                        }
                        stream.set_nodelay(true)?;
                        let (reader, writer) = stream.into_split();
                        handle_client_with_first_payload(reader, writer, hub, first.payload).await
                    }
                    .await;
                    if let Err(error) = result
                        && !is_expected_disconnect(&error)
                    {
                        eprintln!("remote daemon client error: {error}");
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

#[derive(Clone)]
struct PeerStatusWriter {
    root: PathBuf,
    statuses: Arc<Mutex<BTreeMap<String, DaemonPeerStatus>>>,
}

fn same_observed_load(first: &NodeLoad, second: &NodeLoad) -> bool {
    let cpu_close = match (first.cpu_load, second.cpu_load) {
        (Some(first), Some(second)) => (first - second).abs() < 0.05,
        (None, None) => true,
        _ => false,
    };
    let memory_close = match (first.memory_available_bytes, second.memory_available_bytes) {
        (Some(first), Some(second)) => first.abs_diff(second) < 64 * 1024 * 1024,
        (None, None) => true,
        _ => false,
    };
    first.active_turns == second.active_turns
        && first.sessions == second.sessions
        && cpu_close
        && memory_close
        && first.provider_headroom == second.provider_headroom
        && first.accounts == second.accounts
}

fn same_optional_load(first: &Option<NodeLoad>, second: &Option<NodeLoad>) -> bool {
    match (first, second) {
        (Some(first), Some(second)) => same_observed_load(first, second),
        (None, None) => true,
        _ => false,
    }
}

impl PeerStatusWriter {
    fn write(&self) {
        let statuses: Vec<_> = self.statuses.lock().unwrap().values().cloned().collect();
        if let Err(error) = write_json_private(&daemon_peer_status_file(&self.root), &statuses) {
            eprintln!("could not write remote engine peer status: {error}");
        }
    }

    fn update(&self, status: DaemonPeerStatus) {
        let unchanged = self
            .statuses
            .lock()
            .unwrap()
            .get(&status.name)
            .is_some_and(|previous| {
                previous.endpoint == status.endpoint
                    && previous.node == status.node
                    && previous.node_name == status.node_name
                    && previous.connected == status.connected
                    && previous.capabilities == status.capabilities
                    && same_optional_load(&previous.load, &status.load)
                    && previous.sessions == status.sessions
                    && previous.error == status.error
                    && chrono::Utc::now()
                        .signed_duration_since(previous.checked)
                        .num_seconds()
                        < 60
            });
        if unchanged {
            return;
        }
        self.statuses
            .lock()
            .unwrap()
            .insert(status.name.clone(), status);
        self.write();
    }

    fn remove(&self, name: &str) {
        if self.statuses.lock().unwrap().remove(name).is_some() {
            self.write();
        }
    }
}

fn append_hub_event(hub: &Hub, event: EngineEvent) {
    if let Err(error) = hub.append_ordered_event(&event) {
        eprintln!("could not encode remote engine peer event: {error}");
    }
}

fn hub_notice(hub: &Hub, level: NoticeLevel, text: String) {
    append_hub_event(hub, EngineEvent::Notice(Notice { level, text }));
}

#[derive(Default)]
struct HandoffTargetState {
    accounts: Vec<Account>,
    projects: Vec<Project>,
    usage: HashMap<AccountId, UsageState>,
    sessions: HashSet<SessionId>,
}

impl HandoffTargetState {
    fn from_snapshot(snapshot: &hl_core::Snapshot) -> Self {
        Self {
            accounts: snapshot.accounts.clone(),
            projects: snapshot.projects.clone(),
            usage: snapshot.usage.iter().cloned().collect(),
            sessions: snapshot.sessions.iter().map(|session| session.id).collect(),
        }
    }
}

fn journal_agent_events(hub: &Hub, wanted: SessionId) -> Vec<AgentEvent> {
    let entries: Vec<_> = hub
        .journal
        .read()
        .unwrap()
        .entries
        .iter()
        .cloned()
        .collect();
    let mut events = Vec::new();
    for entry in entries {
        let Ok(EngineServerFrame::Event {
            event:
                EngineEvent::Agent {
                    session,
                    event: agent,
                },
            ..
        }) = decode_encoded_frame::<EngineServerFrame>(&entry.frame)
        else {
            continue;
        };
        if session == wanted {
            events.push(agent);
        }
    }
    events
}

fn journal_history_result(
    hub: &Hub,
    wanted: SessionId,
    after_seq: u64,
) -> Option<Result<Vec<AgentEvent>>> {
    let entries = hub.journal.read().unwrap();
    for entry in entries.entries.iter().rev() {
        if entry.seq <= after_seq {
            break;
        }
        let Ok(EngineServerFrame::Event { event, .. }) =
            decode_encoded_frame::<EngineServerFrame>(&entry.frame)
        else {
            continue;
        };
        match event {
            EngineEvent::History {
                session,
                events,
                complete: true,
                ..
            } if session == wanted => return Some(Ok(events)),
            EngineEvent::HistoryError { session, error } if session == wanted => {
                return Some(Err(eyre!(error)));
            }
            _ => {}
        }
    }
    None
}

async fn load_complete_handoff_history(hub: &Hub, session: SessionId) -> Result<Vec<AgentEvent>> {
    let start_seq = hub.journal.read().unwrap().latest_seq();
    let mut subscription = hub.broadcast.subscribe();
    hub.commands
        .send(EngineCommand::LoadHistoryComplete { session })
        .map_err(|_| eyre!("local engine stopped before handoff history loading"))?;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(result) = journal_history_result(hub, session, start_seq) {
                return result;
            }
            match subscription.recv().await {
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    bail!("local engine stopped during handoff history loading")
                }
            }
        }
    })
    .await
    .map_err(|_| eyre!("timed out loading the session history for handoff"))?
}

fn select_handoff_target(
    state: &HandoffTargetState,
    source_account: &Account,
    source_project: &Project,
) -> Result<(Account, Project)> {
    let mut accounts: Vec<_> = state
        .accounts
        .iter()
        .filter(|account| account.provider == source_account.provider)
        .filter(|account| {
            state
                .usage
                .get(&account.id)
                .is_none_or(|usage| !matches!(usage, UsageState::SignedOut))
        })
        .cloned()
        .collect();
    accounts.sort_by_key(|account| account.label != source_account.label);
    let Some(account) = accounts.into_iter().next() else {
        bail!(
            "target node has no signed-in {} account",
            source_account.provider.name()
        );
    };
    let mut projects: Vec<_> = state
        .projects
        .iter()
        .filter(|project| project.name == source_project.name)
        .cloned()
        .collect();
    projects.sort_by_key(|project| project.root.as_os_str().len());
    let Some(project) = projects.into_iter().next() else {
        bail!(
            "target node has no project named {}; add or map that repository there first",
            source_project.name
        );
    };
    Ok((account, project))
}

fn mapped_handoff_cwd(meta: &SessionMeta, source: &Project, target: &Project) -> PathBuf {
    meta.cwd
        .strip_prefix(&source.root)
        .ok()
        .map(|relative| target.root.join(relative))
        .unwrap_or_else(|| target.root.clone())
}

async fn select_auto_handoff_peer(
    peers: &HashMap<String, DaemonPeer>,
    provider: &str,
    repository: &str,
) -> Result<DaemonPeer> {
    use futures_util::StreamExt as _;

    let probes: Vec<_> =
        futures_util::stream::iter(peers.values().cloned().map(|peer| async move {
            (
                peer.clone(),
                probe_remote_capacity(&peer.endpoint, &peer.token).await,
            )
        }))
        .buffer_unordered(8)
        .collect()
        .await;
    let mut statuses = Vec::new();
    let mut by_node = HashMap::new();
    for (peer, probe) in probes {
        let Ok(EngineServerFrame::HelloOk {
            node,
            node_name,
            capabilities,
            load,
            ..
        }) = probe
        else {
            continue;
        };
        by_node.insert(node, peer);
        statuses.push(NodeStatus {
            node,
            name: hl_core::NodeName::new(node_name),
            capabilities,
            load,
            online: true,
        });
    }
    let constraints = hl_core::PlacementConstraints {
        provider: Some(provider.to_owned()),
        repositories: vec![repository.to_owned()],
        ..hl_core::PlacementConstraints::default()
    };
    let selected = hl_core::place_node(&statuses, &constraints).ok_or_else(|| {
        eyre!(
            "no online federated node has capacity for provider {provider} and project {repository}"
        )
    })?;
    by_node
        .get(&selected.node)
        .cloned()
        .ok_or_else(|| eyre!("selected federated node is no longer available"))
}

struct WorkspaceHandoffTransfer {
    worktree: PathBuf,
    package_bytes: u64,
}

fn format_transfer_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn handoff_receive_command() -> &'static str {
    "if command -v hl-handoff >/dev/null 2>&1; then hl-handoff receive --json --no-inbox; elif test -x \"$HOME/.local/bin/hl-handoff\"; then \"$HOME/.local/bin/hl-handoff\" receive --json --no-inbox; elif test -x /opt/homebrew/bin/hl-handoff; then /opt/homebrew/bin/hl-handoff receive --json --no-inbox; elif command -v hyperlattice >/dev/null 2>&1; then hyperlattice handoff receive --json --no-inbox; elif test -x \"$HOME/.local/bin/hyperlattice\"; then \"$HOME/.local/bin/hyperlattice\" handoff receive --json --no-inbox; elif test -x /opt/homebrew/bin/hyperlattice; then /opt/homebrew/bin/hyperlattice handoff receive --json --no-inbox; else echo 'hyperlattice is not installed on the receiving node' >&2; exit 127; fi"
}

async fn transfer_workspace_handoff(
    meta: &SessionMeta,
    events: &[AgentEvent],
    endpoint: &str,
    provider: &str,
    native_id: Option<&str>,
) -> Result<Option<WorkspaceHandoffTransfer>> {
    if !endpoint.starts_with("ssh://") {
        return Ok(None);
    }
    let git_probe = tokio::process::Command::new("git")
        .arg("-C")
        .arg(&meta.cwd)
        .args(["rev-parse", "--is-inside-work-tree"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await?;
    if !git_probe.success() {
        return Ok(None);
    }
    let temp = tempfile::tempdir()?;
    let transcript_path = temp.path().join("transcript.jsonl");
    {
        let file = std::fs::File::create(&transcript_path)?;
        crate::handoff::write_transcript_events(file, &meta.title, &meta.cwd, events)?;
    }
    let package = temp.path().join("workspace.hlhandoff");
    let cwd = meta.cwd.clone();
    let title = meta.title.clone();
    let provider = provider.to_owned();
    let native_id = native_id.map(str::to_owned);
    let create_result = tokio::task::spawn_blocking(move || {
        let mut transcript = std::fs::File::open(&transcript_path)
            .map_err(|error| format!("could not open the handoff transcript: {error}"))?;
        crate::handoff::create(
            &cwd,
            &package,
            crate::handoff::CreateOptions {
                full_history: false,
                include_ignored: false,
                transcript: Some(crate::handoff::TranscriptInput {
                    title,
                    provider: (!provider.is_empty()).then_some(provider),
                    native_id,
                    reader: &mut transcript,
                }),
            },
        )
    })
    .await?
    .map_err(eyre::Error::msg)?;
    let package_path = create_result.output.clone();
    let package_bytes = create_result.package_bytes;
    let _keep_temp = temp;
    let mut command = ssh_command(endpoint, "127.0.0.1:7412")?;
    command
        .arg(handoff_receive_command())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| eyre!("ssh stdin was not piped"))?;
    let mut input = tokio::fs::File::open(&package_path).await?;
    tokio::io::copy(&mut input, &mut stdin).await?;
    drop(stdin);
    let output = tokio::time::timeout(Duration::from_secs(300), child.wait_with_output())
        .await
        .map_err(|_| eyre!("timed out transferring the workspace handoff"))??;
    if !output.status.success() {
        bail!(
            "remote workspace handoff failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| eyre!("remote workspace handoff returned invalid JSON: {error}"))?;
    let worktree = value
        .get("worktree")
        .and_then(|worktree| worktree.as_str())
        .map(PathBuf::from)
        .ok_or_else(|| eyre!("remote workspace handoff did not return a worktree"))?;
    Ok(Some(WorkspaceHandoffTransfer {
        worktree,
        package_bytes,
    }))
}

async fn perform_handoff(hub: Arc<Hub>, session: SessionId, node: String) -> Result<()> {
    let Some(meta) = hub.session_meta.read().unwrap().get(&session).cloned() else {
        bail!("session is not available on this daemon");
    };
    let status = hub
        .session_status
        .read()
        .unwrap()
        .get(&session)
        .copied()
        .unwrap_or(SessionStatus::Idle);
    if matches!(
        status,
        SessionStatus::Running | SessionStatus::WaitingPermission
    ) {
        bail!("wait until the session is idle before handing it off");
    }
    let source_account = hub
        .accounts
        .read()
        .unwrap()
        .get(&meta.account)
        .cloned()
        .ok_or_else(|| eyre!("the session account is unavailable"))?;
    let source_project = hub
        .projects
        .read()
        .unwrap()
        .get(&meta.project)
        .cloned()
        .ok_or_else(|| eyre!("the session project is unavailable"))?;
    let peer = if node == "auto" {
        let peers = hub.peers.read().unwrap().clone();
        select_auto_handoff_peer(&peers, source_account.provider.slug(), &source_project.name)
            .await?
    } else {
        let peers = hub.peers.read().unwrap();
        peers
            .get(&node)
            .cloned()
            .or_else(|| {
                peers
                    .values()
                    .find(|peer| peer.name.eq_ignore_ascii_case(&node))
                    .cloned()
            })
            .ok_or_else(|| eyre!("unknown federated daemon node {node}"))?
    };
    let native_id = hub.session_native.read().unwrap().get(&session).cloned();
    let mut events = load_complete_handoff_history(&hub, session).await?;
    if events.is_empty() {
        events = journal_agent_events(&hub, session);
    }
    if events.is_empty() && native_id.is_none() {
        bail!("the session has no transferable transcript or native checkpoint");
    }

    let (transport, hello) = connect_and_hello_inner(
        &peer.endpoint,
        &peer.token,
        "hyperlattice-handoff",
        &format!("handoff-{}", Uuid::new_v4()),
        HelloOptions {
            skip_replay: true,
            control_snapshot: true,
            ..HelloOptions::default()
        },
    )
    .await?;
    let snapshot = match hello {
        EngineServerFrame::HelloOk { snapshot, .. } => snapshot,
        _ => bail!("target daemon sent an unexpected handshake"),
    }
    .ok_or_else(|| eyre!("target daemon did not return a control-plane snapshot"))?;
    let (mut reader, mut writer) = tokio::io::split(transport);
    let target_state = HandoffTargetState::from_snapshot(&snapshot);
    let before_sessions = target_state.sessions.clone();
    let (target_account, target_project) =
        select_handoff_target(&target_state, &source_account, &source_project)?;
    let workspace_transfer = transfer_workspace_handoff(
        &meta,
        &events,
        &peer.endpoint,
        source_account.provider.slug(),
        native_id.as_deref(),
    )
    .await
    .map_err(|error| eyre!("could not transfer the workspace state: {error}"))?;
    let target_cwd = workspace_transfer
        .as_ref()
        .map(|transfer| transfer.worktree.clone())
        .unwrap_or_else(|| mapped_handoff_cwd(&meta, &source_project, &target_project));
    let continuation = native_id.is_some();
    let import = EngineCommand::ImportSession {
        account: target_account.id,
        project: target_project.id,
        title: meta.title.clone(),
        cwd: target_cwd,
        events,
        native_id,
        resume_context: true,
    };
    write_frame(
        &mut writer,
        &EngineClientFrame::Command {
            id: 1,
            command: import,
        },
    )
    .await?;

    let transferred = tokio::time::timeout(Duration::from_secs(20), async {
        let mut acknowledged = false;
        let mut pending_events = std::collections::VecDeque::new();
        loop {
            if let Some(event) = pending_events.pop_front() {
                match event {
                    EngineEvent::SessionUpserted(imported)
                        if !before_sessions.contains(&imported.id)
                            && imported.account == target_account.id
                            && imported.project == target_project.id
                            && imported.title == meta.title =>
                    {
                        return Ok(imported.id);
                    }
                    EngineEvent::Notice(notice)
                        if acknowledged
                            && matches!(
                                notice.level,
                                NoticeLevel::Warning | NoticeLevel::Error
                            ) =>
                    {
                        bail!(notice.text);
                    }
                    _ => {}
                }
                continue;
            }
            let Some(payload) = read_frame(&mut reader).await? else {
                bail!("target daemon disconnected during handoff");
            };
            match decode_frame::<EngineServerFrame>(&payload)? {
                EngineServerFrame::CommandAck { id: 1 } => acknowledged = true,
                EngineServerFrame::Event { event, .. } => pending_events.push_back(event),
                EngineServerFrame::Events { events } => {
                    pending_events.extend(events.into_iter().map(|(_, event)| event));
                }
                EngineServerFrame::Error { message } => bail!(message),
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| eyre!("timed out waiting for the target daemon to import the session"))??;

    if hub
        .commands
        .send(EngineCommand::ArchiveSession { session })
        .is_err()
    {
        hub_notice(
            &hub,
            NoticeLevel::Warning,
            "The handoff finished, but the source engine stopped before archiving the source chat."
                .into(),
        );
    }
    let workspace_detail = workspace_transfer.as_ref().map_or_else(
        || {
            if peer.endpoint.starts_with("ssh://") {
                "; workspace state was not transferred".to_owned()
            } else {
                "; workspace transfer requires an ssh node, so only conversation state moved"
                    .to_owned()
            }
        },
        |transfer| {
            format!(
                "; workspace state restored at {} ({} transferred)",
                transfer.worktree.display(),
                format_transfer_size(transfer.package_bytes)
            )
        },
    );
    let summary = if continuation {
        format!(
            "Handoff {session} succeeded: handed off {:?} to {}; provider-native resume will be attempted, with compact transcript context as a fallback{workspace_detail}. The source chat was archived.",
            meta.title, peer.name
        )
    } else {
        format!(
            "Handoff {session} succeeded: handed off {:?} to {} as a transcript copy; future prompts carry compact transcript context but no provider-native checkpoint{workspace_detail}. The source chat was archived.",
            meta.title, peer.name
        )
    };
    hub_notice(
        &hub,
        if continuation {
            NoticeLevel::Success
        } else {
            NoticeLevel::Warning
        },
        format!(
            "{summary} Open it with `hyperlattice daemon connect --node {} --session {transferred}`.",
            peer.name
        ),
    );
    Ok(())
}

fn request_handoff(hub: Arc<Hub>, session: SessionId, node: String) {
    if hub.active_handoffs.read().unwrap().contains(&session) {
        hub_notice(
            &hub,
            NoticeLevel::Warning,
            format!("A handoff of {session} is already in progress."),
        );
        return;
    }
    let active = matches!(
        hub.session_status.read().unwrap().get(&session),
        Some(SessionStatus::Running | SessionStatus::WaitingPermission)
    );
    if active {
        hub.pending_handoffs
            .write()
            .unwrap()
            .insert(session, node.clone());
        hub_notice(
            &hub,
            NoticeLevel::Info,
            format!("Queued handoff to {node}; it will start when the active turn finishes."),
        );
        return;
    }
    spawn_handoff(hub, session, node);
}

fn spawn_pending_handoff_manager(hub: &Arc<Hub>) {
    let hub = Arc::clone(hub);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
                () = hub.shutdown.notified() => return,
            }
            if hub.stopped.load(Ordering::Relaxed) {
                return;
            }
            let ready: Vec<(SessionId, String)> = {
                let statuses = hub.session_status.read().unwrap();
                let sessions = hub.sessions.read().unwrap();
                hub.pending_handoffs
                    .read()
                    .unwrap()
                    .iter()
                    .filter(|(session, _)| {
                        sessions.contains(*session)
                            && matches!(
                                statuses.get(*session),
                                Some(SessionStatus::Idle | SessionStatus::Failed)
                            )
                    })
                    .map(|(session, node)| (*session, node.clone()))
                    .collect()
            };
            for (session, node) in ready {
                hub.pending_handoffs.write().unwrap().remove(&session);
                spawn_handoff(Arc::clone(&hub), session, node);
            }
        }
    });
}

fn spawn_handoff(hub: Arc<Hub>, session: SessionId, node: String) {
    if !hub.active_handoffs.write().unwrap().insert(session) {
        hub_notice(
            &hub,
            NoticeLevel::Warning,
            format!("A handoff of {session} is already in progress."),
        );
        return;
    }
    tokio::spawn(async move {
        if let Err(error) = perform_handoff(Arc::clone(&hub), session, node.clone()).await {
            hub_notice(
                &hub,
                NoticeLevel::Error,
                format!("Handoff {session} to {node} failed: {error}"),
            );
        }
        hub.active_handoffs.write().unwrap().remove(&session);
    });
}

struct ObservedPeer {
    node: NodeId,
    node_name: String,
    connected: bool,
    sessions: Vec<NodeSessionSummary>,
    session_summary_version: u64,
    session_summary_epoch: u64,
    capabilities: NodeCapabilities,
    load: NodeLoad,
}

struct PeerProbe {
    node: Option<NodeId>,
    node_name: Option<String>,
    capabilities: Option<NodeCapabilities>,
    load: Option<NodeLoad>,
    sessions: Vec<NodeSessionSummary>,
}

fn peer_status(
    peer: &DaemonPeer,
    probe: PeerProbe,
    connected: bool,
    error: Option<String>,
) -> DaemonPeerStatus {
    DaemonPeerStatus {
        name: peer.name.clone(),
        endpoint: peer.endpoint.clone(),
        node: probe.node,
        node_name: probe.node_name,
        connected,
        capabilities: probe.capabilities,
        load: probe.load,
        sessions: probe.sessions,
        checked: chrono::Utc::now(),
        error,
    }
}

fn record_peer_failure(
    hub: &Hub,
    peer: &DaemonPeer,
    status: Option<&PeerStatusWriter>,
    current: &mut Option<ObservedPeer>,
    error: String,
) {
    if let Some(observed) = current.as_mut()
        && observed.connected
    {
        append_hub_event(
            hub,
            EngineEvent::PeerNode {
                node: observed.node,
                name: observed.node_name.clone(),
                connected: false,
                sessions: Vec::new(),
                capabilities: None,
                load: None,
            },
        );
        observed.connected = false;
    }
    if let Some(status) = status {
        let (node, node_name) = current
            .as_ref()
            .map(|observed| (Some(observed.node), Some(observed.node_name.clone())))
            .unwrap_or((None, None));
        let previous = status.statuses.lock().unwrap().get(&peer.name).cloned();
        status.update(peer_status(
            peer,
            PeerProbe {
                node,
                node_name,
                capabilities: previous
                    .as_ref()
                    .and_then(|status| status.capabilities.clone()),
                load: previous.as_ref().and_then(|status| status.load.clone()),
                sessions: previous.map(|status| status.sessions).unwrap_or_default(),
            },
            false,
            Some(error),
        ));
    }
}

fn spawn_peer_watcher(
    hub: Arc<Hub>,
    peer: DaemonPeer,
    status: Option<PeerStatusWriter>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut current: Option<ObservedPeer> = None;
        loop {
            if hub.stopped.load(Ordering::Relaxed) {
                return;
            }
            let known_session_summary =
                current
                    .as_ref()
                    .filter(|observed| observed.connected)
                    .map(|observed| {
                        (
                            observed.session_summary_version,
                            observed.session_summary_epoch,
                        )
                    });
            match probe_remote_peer(
                &peer.endpoint,
                &peer.token,
                known_session_summary.map(|(version, _)| version),
                known_session_summary.map(|(_, epoch)| epoch),
            )
            .await
            {
                Ok(EngineServerFrame::HelloOk {
                    node,
                    node_name,
                    capabilities,
                    load,
                    sessions,
                    epoch,
                    session_summary_version,
                    ..
                }) => {
                    let session_summary_epoch = epoch.unwrap_or_default();
                    let reuse_sessions = known_session_summary
                        == Some((session_summary_version, session_summary_epoch))
                        && sessions.is_empty();
                    let sessions = if reuse_sessions {
                        current
                            .as_ref()
                            .map(|observed| observed.sessions.clone())
                            .unwrap_or_default()
                    } else {
                        sessions
                    };
                    let changed = current.as_ref().is_none_or(|observed| {
                        observed.node != node
                            || observed.node_name != node_name
                            || !observed.connected
                            || observed.sessions != sessions
                            || observed.capabilities != capabilities
                            || !same_observed_load(&observed.load, &load)
                    });
                    if changed {
                        append_hub_event(
                            &hub,
                            EngineEvent::PeerNode {
                                node,
                                name: node_name.clone(),
                                connected: true,
                                sessions: sessions.clone(),
                                capabilities: Some(capabilities.clone()),
                                load: Some(load.clone()),
                            },
                        );
                    }
                    current = Some(ObservedPeer {
                        node,
                        node_name: node_name.clone(),
                        connected: true,
                        sessions: sessions.clone(),
                        session_summary_version,
                        session_summary_epoch,
                        capabilities: capabilities.clone(),
                        load: load.clone(),
                    });
                    if let Some(status) = &status {
                        status.update(peer_status(
                            &peer,
                            PeerProbe {
                                node: Some(node),
                                node_name: Some(node_name),
                                capabilities: Some(capabilities),
                                load: Some(load),
                                sessions,
                            },
                            true,
                            None,
                        ));
                    }
                }
                Ok(_) => record_peer_failure(
                    &hub,
                    &peer,
                    status.as_ref(),
                    &mut current,
                    "unexpected remote engine peer response".to_owned(),
                ),
                Err(error) => record_peer_failure(
                    &hub,
                    &peer,
                    status.as_ref(),
                    &mut current,
                    error.to_string(),
                ),
            }
            let reconnecting = current.as_ref().is_none_or(|observed| !observed.connected);
            let delay = if reconnecting { 3 } else { 10 };
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(delay)) => {}
                () = hub.shutdown.notified() => return,
            }
        }
    })
}

fn spawn_peer_manager(hub: &Arc<Hub>, initial: Vec<DaemonPeer>, root: Option<&Path>) {
    let Some(root) = root.map(Path::to_path_buf) else {
        for peer in initial {
            spawn_peer_watcher(Arc::clone(hub), peer, None);
        }
        return;
    };
    let hub = Arc::clone(hub);
    tokio::spawn(async move {
        let status = PeerStatusWriter {
            root: root.clone(),
            statuses: Arc::new(Mutex::new(BTreeMap::new())),
        };
        let mut watchers = HashMap::<String, (DaemonPeer, tokio::task::JoinHandle<()>)>::new();
        for peer in initial {
            let handle = spawn_peer_watcher(Arc::clone(&hub), peer.clone(), Some(status.clone()));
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
            *hub.peers.write().unwrap() = desired.clone();
            watchers.retain(|name, (_, handle)| {
                let keep = desired.contains_key(name);
                if !keep {
                    handle.abort();
                    status.remove(name);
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
                let handle =
                    spawn_peer_watcher(Arc::clone(&hub), peer.clone(), Some(status.clone()));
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

fn is_expected_disconnect(error: &eyre::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some_and(|error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
        )
    })
}

struct MultiplexedFirstFrame {
    wire: Vec<u8>,
    payload: Vec<u8>,
    kind: u8,
}

async fn read_multiplexed_first_frame<R>(reader: &mut R) -> std::io::Result<MultiplexedFirstFrame>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut header = [0_u8; 4];
    reader.read_exact(&mut header).await?;
    let header = u32::from_le_bytes(header);
    let compression = header & FRAME_FLAGS;
    let length = (header & !FRAME_FLAGS) as usize;
    if length == 0 || length > FIRST_FRAME_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid first multiplexed frame length",
        ));
    }
    let mut compressed_payload = vec![0_u8; length];
    reader.read_exact(&mut compressed_payload).await?;
    let mut wire = Vec::with_capacity(4 + compressed_payload.len());
    wire.extend_from_slice(&header.to_le_bytes());
    wire.extend_from_slice(&compressed_payload);
    let payload =
        decompress_frame_payload_with_limit(compression, compressed_payload, FIRST_FRAME_LIMIT)
            .map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string())
            })?;
    if payload.is_empty() || payload.len() > FIRST_FRAME_LIMIT {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid first multiplexed frame payload",
        ));
    }
    Ok(MultiplexedFirstFrame {
        wire,
        kind: payload[0],
        payload,
    })
}

fn rewrite_mux_hello_token(
    first_frame: &[u8],
    daemon_token: &str,
    mux_token: Option<&str>,
) -> Vec<u8> {
    let Some(mux_token) = mux_token else {
        return first_frame.to_vec();
    };
    if mux_token == daemon_token || first_frame.len() < 5 {
        return first_frame.to_vec();
    }
    let length = u32::from_le_bytes(first_frame[..4].try_into().unwrap_or_default()) as usize;
    if length == 0 || first_frame.len() != length + 4 || first_frame[4] != MUX_FRAME_HELLO {
        return first_frame.to_vec();
    }
    let json = &first_frame[5..];
    let Ok(mut hello) = serde_json::from_slice::<serde_json::Value>(json) else {
        return first_frame.to_vec();
    };
    let Some(object) = hello.as_object_mut() else {
        return first_frame.to_vec();
    };
    if object.get("token").and_then(serde_json::Value::as_str) != Some(daemon_token) {
        return first_frame.to_vec();
    }
    object.insert(
        "token".to_owned(),
        serde_json::Value::String(mux_token.to_owned()),
    );
    let Ok(json) = serde_json::to_vec(&hello) else {
        return first_frame.to_vec();
    };
    let length = json.len() + 1;
    if length > FIRST_FRAME_LIMIT {
        return first_frame.to_vec();
    }
    let mut rewritten = Vec::with_capacity(4 + length);
    rewritten.extend_from_slice(&(length as u32).to_le_bytes());
    rewritten.push(MUX_FRAME_HELLO);
    rewritten.extend_from_slice(&json);
    rewritten
}

async fn proxy_mux_connection(
    mut client: TcpStream,
    first_frame: Vec<u8>,
    target: MuxProxyTarget,
    daemon_token: &str,
) -> Result<()> {
    let first_frame = rewrite_mux_hello_token(&first_frame, daemon_token, target.token.as_deref());
    let mut mux =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(target.endpoint)).await??;
    mux.set_nodelay(true)?;
    mux.write_all(&first_frame).await?;
    tokio::io::copy_bidirectional_with_sizes(&mut client, &mut mux, 64 * 1024, 64 * 1024).await?;
    Ok(())
}

async fn handle_client_with_first_payload(
    mut reader: tokio::net::tcp::OwnedReadHalf,
    mut writer: OwnedWriteHalf,
    hub: Arc<Hub>,
    payload: Vec<u8>,
) -> Result<()> {
    let hello: EngineClientFrame = decode_frame(&payload)?;
    let EngineClientFrame::Hello {
        token,
        protocol,
        client: _,
        client_id,
        after_seq,
        skip_replay,
        control_snapshot,
        include_sessions,
        probe_only,
        session_summary_version,
        session_summary_epoch,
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

    if probe_only {
        let latest_seq = hub.journal.read().unwrap().latest_seq();
        let capabilities = hub.capabilities.read().unwrap().clone();
        let load = hub.load();
        let current_session_summary_version = hub.session_summary_version.load(Ordering::Relaxed);
        let sessions = if include_sessions
            && !(session_summary_version == Some(current_session_summary_version)
                && session_summary_epoch == Some(hub.epoch))
        {
            hub.session_summaries()
        } else {
            Vec::new()
        };
        let snapshot = control_snapshot.then(|| Box::new(hub.snapshot()));
        write_frame(
            &mut writer,
            &EngineServerFrame::HelloOk {
                protocol: REMOTE_ENGINE_PROTOCOL,
                node: hub.node,
                node_name: hub.node_name.clone(),
                latest_seq,
                capabilities,
                load,
                sessions,
                snapshot,
                epoch: Some(hub.epoch),
                session_summary_version: current_session_summary_version,
            },
        )
        .await?;
        return Ok(());
    }

    let subscription = hub.broadcast.subscribe();
    let (latest_seq, replay) = if skip_replay {
        (hub.journal.read().unwrap().latest_seq(), Vec::new())
    } else {
        hub.replay(after_seq)?
    };
    let (control_sender, control_receiver) = mpsc::unbounded_channel();
    let (write_sender, write_receiver) = frame_queue(CLIENT_QUEUE_BYTES);
    tokio::spawn(async move {
        let _ = write_wire_frames(writer, write_receiver).await;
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
            HelloOptions {
                control_snapshot,
                include_sessions,
                session_summary_version,
                session_summary_epoch,
                ..HelloOptions::default()
            },
        )
        .await
            && !is_expected_disconnect(&error)
        {
            eprintln!("remote engine writer error: {error}");
        }
    });

    loop {
        let payload = match read_frame(&mut reader).await {
            Ok(Some(payload)) => payload,
            Ok(None) => return Ok(()),
            Err(error) if is_expected_disconnect(&error) => return Ok(()),
            Err(error) => return Err(error),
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
                if !duplicate {
                    match command {
                        EngineCommand::HandoffSession { session, node } => {
                            request_handoff(Arc::clone(&hub), session, node);
                        }
                        EngineCommand::RespondPermission {
                            session,
                            request,
                            option,
                        } => {
                            if hub.accept_permission_response(session, &request, &option) {
                                let command = EngineCommand::RespondPermission {
                                    session,
                                    request: request.clone(),
                                    option: option.clone(),
                                };
                                if hub.commands.send(command).is_err() {
                                    return Ok(());
                                }
                                append_hub_event(
                                    &hub,
                                    EngineEvent::Agent {
                                        session,
                                        event: AgentEvent::PermissionResolved {
                                            id: request,
                                            option,
                                        },
                                    },
                                );
                            }
                        }
                        EngineCommand::RespondQuestion {
                            session,
                            request,
                            answers,
                        } => {
                            if hub.accept_question_response(session, &request, &answers) {
                                let command = EngineCommand::RespondQuestion {
                                    session,
                                    request: request.clone(),
                                    answers: answers.clone(),
                                };
                                if hub.commands.send(command).is_err() {
                                    return Ok(());
                                }
                                append_hub_event(
                                    &hub,
                                    EngineEvent::Agent {
                                        session,
                                        event: AgentEvent::QuestionResolved {
                                            id: request,
                                            answers,
                                        },
                                    },
                                );
                            }
                        }
                        command => {
                            if hub.commands.send(command).is_err() {
                                return Ok(());
                            }
                        }
                    }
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
        while held.len() < EVENT_BATCH_MAX_FRAMES {
            match frames.try_recv() {
                Ok(frame) => held.push(frame),
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => break,
            }
        }
        let outgoing = batch_wire_frames(&held);
        let mut frame_index = 0;
        let mut frame_offset = 0;
        while frame_index < outgoing.len() {
            let mut slices = Vec::with_capacity(outgoing.len() - frame_index);
            slices.push(std::io::IoSlice::new(
                &outgoing[frame_index][frame_offset..],
            ));
            slices.extend(
                outgoing[frame_index + 1..]
                    .iter()
                    .map(|frame| std::io::IoSlice::new(frame)),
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
            while frame_index < outgoing.len() && frame_offset >= outgoing[frame_index].len() {
                frame_offset -= outgoing[frame_index].len();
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

const EVENT_BATCH_MAX_FRAMES: usize = 64;
const EVENT_BATCH_MAX_FRAME_BYTES: usize = 16 * 1024;
const EVENT_BATCH_MAX_BYTES: usize = 64 * 1024;
type BatchableFrame = (Arc<Vec<u8>>, (u64, EngineEvent));

fn encode_frame_batch(batch: &[BatchableFrame]) -> bincode::Result<Vec<u8>> {
    let events = batch
        .iter()
        .map(|(_, (seq, event))| (*seq, event))
        .collect::<Vec<_>>();
    encode_frame(&EngineServerFrameRef::Events { events })
}

fn frame_decompressed_len(frame: &[u8]) -> Option<usize> {
    if frame.len() < 8 {
        return None;
    }
    let header = u32::from_le_bytes(frame[..4].try_into().ok()?);
    let compression = header & FRAME_FLAGS;
    let length = (header & !FRAME_FLAGS) as usize;
    if frame.len() != length + 4 {
        return None;
    }
    if compression == 0 {
        return Some(length);
    }
    if !matches!(compression, FRAME_COMPRESSED_LZ4 | FRAME_COMPRESSED_ZSTD) {
        return None;
    }
    Some(u32::from_le_bytes(frame[4..8].try_into().ok()?) as usize)
}

fn small_batch_event(frame: &[u8]) -> Option<(usize, (u64, EngineEvent))> {
    if frame.len() > EVENT_BATCH_MAX_FRAME_BYTES {
        return None;
    }
    let decompressed_len = frame_decompressed_len(frame)?;
    if decompressed_len > EVENT_BATCH_MAX_FRAME_BYTES {
        return None;
    }
    match decode_encoded_frame::<EngineServerFrame>(frame).ok()? {
        EngineServerFrame::Event { seq, event } => Some((decompressed_len, (seq, event))),
        _ => None,
    }
}

fn batch_wire_frames(frames: &[QueuedFrame]) -> Vec<Arc<Vec<u8>>> {
    if frames.len() < 2 {
        return frames
            .iter()
            .map(|frame| Arc::clone(&frame.bytes))
            .collect();
    }
    let mut out = Vec::with_capacity(frames.len());
    let mut batch: Vec<BatchableFrame> = Vec::new();
    let mut batch_bytes = 0;
    let flush = |out: &mut Vec<Arc<Vec<u8>>>, batch: &mut Vec<BatchableFrame>| {
        if batch.len() == 1 {
            out.push(Arc::clone(&batch[0].0));
        } else if batch.len() > 1 {
            if let Ok(frame) = encode_frame_batch(batch) {
                out.push(Arc::new(frame));
            } else {
                out.extend(batch.iter().map(|(frame, _)| Arc::clone(frame)));
            }
        }
        batch.clear();
    };
    for frame in frames {
        if let Some((decompressed_len, event)) = small_batch_event(&frame.bytes) {
            if batch_bytes + decompressed_len > EVENT_BATCH_MAX_BYTES {
                flush(&mut out, &mut batch);
                batch_bytes = 0;
            }
            batch_bytes += decompressed_len;
            batch.push((Arc::clone(&frame.bytes), event));
        } else {
            flush(&mut out, &mut batch);
            batch_bytes = 0;
            out.push(Arc::clone(&frame.bytes));
        }
    }
    flush(&mut out, &mut batch);
    out
}

async fn write_client(
    writer: FrameQueueSender,
    hub: Arc<Hub>,
    latest_seq: u64,
    replay: Vec<Arc<JournalEntry>>,
    mut subscription: broadcast::Receiver<u64>,
    mut control: mpsc::UnboundedReceiver<u64>,
    hello_options: HelloOptions,
) -> Result<()> {
    let load = hub.load();
    let session_summary_version = hub.session_summary_version.load(Ordering::Relaxed);
    let sessions = if hello_options.include_sessions
        && !(hello_options.session_summary_version == Some(session_summary_version)
            && hello_options.session_summary_epoch == Some(hub.epoch))
    {
        hub.session_summaries()
    } else {
        Vec::new()
    };
    queue_frame(
        &writer,
        &EngineServerFrame::HelloOk {
            protocol: REMOTE_ENGINE_PROTOCOL,
            node: hub.node,
            node_name: hub.node_name.clone(),
            latest_seq,
            capabilities: hub.capabilities.read().unwrap().clone(),
            load,
            sessions,
            snapshot: hello_options
                .control_snapshot
                .then(|| Box::new(hub.snapshot())),
            epoch: Some(hub.epoch),
            session_summary_version,
        },
    )?;
    let mut written = latest_seq;
    for entry in replay {
        written = written.max(entry.seq);
        writer.send_wait(Arc::clone(&entry.frame)).await?;
    }
    let ping = Arc::new(encode_frame(&EngineServerFrame::Ping)?);
    let mut heartbeat = tokio::time::interval_at(
        tokio::time::Instant::now() + HEARTBEAT_INTERVAL,
        HEARTBEAT_INTERVAL,
    );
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
                        let mut end = seq;
                        let mut drained = 1;
                        while drained < EVENT_BATCH_MAX_FRAMES {
                            match subscription.try_recv() {
                                Ok(next) => {
                                    end = end.max(next);
                                    drained += 1;
                                }
                                Err(broadcast::error::TryRecvError::Empty) => break,
                                Err(broadcast::error::TryRecvError::Lagged(_))
                                | Err(broadcast::error::TryRecvError::Closed) => return Ok(()),
                            }
                        }
                        if end <= written {
                            continue;
                        }
                        let entries = {
                            let journal = hub.journal.read().unwrap();
                            (written + 1..=end)
                                .map(|seq| {
                                    journal.get(seq).ok_or_else(|| {
                                        eyre!("remote engine event expired before delivery")
                                    })
                                })
                                .collect::<Result<Vec<_>>>()?
                        };
                        written = end;
                        for entry in entries {
                            queue_encoded_frame(&writer, &entry.frame)?;
                        }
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

fn lock_daemon_root(root: &Path) -> Result<std::fs::File> {
    #[cfg(unix)]
    {
        let file = std::fs::File::open(root)?;
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(file),
            Err(rustix::io::Errno::WOULDBLOCK) => {
                bail!(
                    "another Hyperlattice daemon is already using {}",
                    root.display()
                )
            }
            Err(error) => Err(error.into()),
        }
    }
    #[cfg(not(unix))]
    {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(root.join(".daemon.lock"))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                bail!(
                    "another Hyperlattice daemon is already using {}",
                    root.display()
                )
            }
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }
}

pub async fn run_daemon(
    root: PathBuf,
    listen: ListenOptions,
    live_options: LiveOptions,
    node_name: Option<String>,
    node_tags: Vec<String>,
    max_concurrency: Option<usize>,
    mux_proxy: Option<String>,
) -> Result<()> {
    std::fs::create_dir_all(&root)
        .with_context(|| format!("could not create {}", root.display()))?;
    let _daemon_lock = lock_daemon_root(&root)?;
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
    let _ = std::fs::remove_file(daemon_peer_status_file(&root));
    let engine = live::spawn(live_options);
    let result = serve_remote_engine_inner(
        listener,
        identity.token,
        identity.node,
        node_name,
        engine,
        RemoteServerExtras {
            journal_path: Some(root.join("events.journal")),
            peers: read_daemon_peers(&root),
            node_tags,
            max_concurrency,
            mux_proxy: mux_proxy.map_or(MuxProxyMode::Auto, MuxProxyMode::Fixed),
        },
    )
    .await;
    let _ = std::fs::remove_file(daemon_file(&root));
    let _ = std::fs::remove_file(daemon_peer_status_file(&root));
    result
}

pub fn default_ssh_remote() -> String {
    format!("127.0.0.1:{DEFAULT_REMOTE_ENGINE_PORT}")
}

fn configure_ssh_stdio(command: &mut tokio::process::Command) {
    command
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
}

pub async fn discover_ssh_daemon(endpoint: &str) -> Result<DaemonFile> {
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
    Ok(serde_json::from_slice(&output.stdout)?)
}

pub async fn discover_ssh_token(endpoint: &str) -> Result<String> {
    Ok(discover_ssh_daemon(endpoint).await?.token)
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
        && probe_remote_capacity(endpoint, &token).await.is_ok()
    {
        return Ok(token);
    }
    start_ssh_daemon(endpoint).await?;
    for _ in 0..30 {
        if let Ok(token) = discover_ssh_token(endpoint).await
            && probe_remote_capacity(endpoint, &token).await.is_ok()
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
    connect_and_hello_inner(
        endpoint,
        token,
        client,
        client_id,
        HelloOptions {
            after_seq,
            ..HelloOptions::default()
        },
    )
    .await
}

async fn connect_and_hello_inner(
    endpoint: &str,
    token: &str,
    client: &str,
    client_id: &str,
    hello_options: HelloOptions,
) -> Result<(Transport, EngineServerFrame)> {
    let default_remote = default_ssh_remote();
    let mut stream =
        tokio::time::timeout(CONNECT_TIMEOUT, open_transport(endpoint, &default_remote)).await??;
    write_frame(
        &mut stream,
        &EngineClientFrame::Hello {
            token: token.to_owned(),
            protocol: hello_options.protocol.unwrap_or(REMOTE_ENGINE_PROTOCOL),
            client: client.to_owned(),
            client_id: client_id.to_owned(),
            after_seq: hello_options.after_seq,
            skip_replay: hello_options.skip_replay,
            control_snapshot: hello_options.control_snapshot,
            include_sessions: hello_options.include_sessions,
            probe_only: hello_options.probe_only,
            session_summary_version: hello_options.session_summary_version,
            session_summary_epoch: hello_options.session_summary_epoch,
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
        | EngineServerFrame::Events { .. }
        | EngineServerFrame::Ping
        | EngineServerFrame::CommandAck { .. } => {
            bail!("remote engine sent an event before handshake")
        }
    }
}

pub async fn send_remote_command(
    endpoint: &str,
    token: &str,
    command: EngineCommand,
) -> Result<()> {
    send_remote_command_and_wait(endpoint, token, command, None, CONNECT_TIMEOUT)
        .await
        .map(|_| ())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommandResult {
    Acknowledged,
    Notice { level: NoticeLevel, text: String },
}

pub async fn send_remote_command_and_wait(
    endpoint: &str,
    token: &str,
    command: EngineCommand,
    notice_containing: Option<&str>,
    wait: Duration,
) -> Result<RemoteCommandResult> {
    let (mut stream, _) = connect_and_hello_inner(
        endpoint,
        token,
        "hyperlattice-cli",
        &format!("hyperlattice-cli-{}", Uuid::new_v4()),
        HelloOptions {
            skip_replay: true,
            ..HelloOptions::default()
        },
    )
    .await?;
    write_frame(&mut stream, &EngineClientFrame::Command { id: 1, command }).await?;
    tokio::time::timeout(wait.max(CONNECT_TIMEOUT), async {
        let mut acknowledged = false;
        loop {
            let Some(payload) = read_frame(&mut stream).await? else {
                bail!("remote engine disconnected before acknowledging the command");
            };
            match decode_frame::<EngineServerFrame>(&payload)? {
                EngineServerFrame::CommandAck { id: 1 } => {
                    acknowledged = true;
                    if notice_containing.is_none() {
                        return Ok(RemoteCommandResult::Acknowledged);
                    }
                }
                EngineServerFrame::Event {
                    event: EngineEvent::Notice(notice),
                    ..
                } if notice_containing.is_some_and(|needle| notice.text.contains(needle)) => {
                    if notice.level == NoticeLevel::Error {
                        bail!(notice.text);
                    }
                    return Ok(RemoteCommandResult::Notice {
                        level: notice.level,
                        text: notice.text,
                    });
                }
                EngineServerFrame::Events { events } => {
                    for (_, event) in events {
                        let EngineEvent::Notice(notice) = event else {
                            continue;
                        };
                        if notice_containing.is_some_and(|needle| notice.text.contains(needle)) {
                            if notice.level == NoticeLevel::Error {
                                bail!(notice.text);
                            }
                            return Ok(RemoteCommandResult::Notice {
                                level: notice.level,
                                text: notice.text,
                            });
                        }
                    }
                }
                EngineServerFrame::Error { message } if !acknowledged => bail!(message),
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| eyre!("timed out waiting for the remote daemon"))
    .and_then(|result| result)
}

pub async fn ping_remote(endpoint: &str, token: &str) -> Result<EngineServerFrame> {
    let (_, hello) = connect_and_hello_inner(
        endpoint,
        token,
        "hyperlattice-cli",
        "hyperlattice-cli",
        HelloOptions {
            skip_replay: true,
            include_sessions: true,
            probe_only: true,
            ..HelloOptions::default()
        },
    )
    .await?;
    Ok(hello)
}

async fn probe_remote_peer(
    endpoint: &str,
    token: &str,
    session_summary_version: Option<u64>,
    session_summary_epoch: Option<u64>,
) -> Result<EngineServerFrame> {
    let (_, hello) = connect_and_hello_inner(
        endpoint,
        token,
        "hyperlattice-cli",
        "hyperlattice-cli",
        HelloOptions {
            skip_replay: true,
            include_sessions: true,
            probe_only: true,
            session_summary_version,
            session_summary_epoch,
            ..HelloOptions::default()
        },
    )
    .await?;
    Ok(hello)
}

/// Probes current node capabilities and load with a one-shot handshake, without
/// paying the server-side or network cost of serializing recent session summaries.
pub async fn probe_remote_capacity(endpoint: &str, token: &str) -> Result<EngineServerFrame> {
    let (_, hello) = connect_and_hello_inner(
        endpoint,
        token,
        "hyperlattice-cli",
        "hyperlattice-cli",
        HelloOptions {
            skip_replay: true,
            probe_only: true,
            ..HelloOptions::default()
        },
    )
    .await?;
    Ok(hello)
}

pub async fn stop_remote(endpoint: &str, token: &str) -> Result<()> {
    stop_remote_with_protocol(endpoint, token, REMOTE_ENGINE_PROTOCOL).await
}

pub async fn stop_remote_with_protocol(endpoint: &str, token: &str, protocol: u16) -> Result<()> {
    let (mut stream, _) = connect_and_hello_inner(
        endpoint,
        token,
        "hyperlattice-cli",
        "hyperlattice-cli",
        HelloOptions {
            protocol: Some(protocol),
            ..HelloOptions::default()
        },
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
    Frame(Box<EngineServerFrame>),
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
                Ok(frame) => ConnectionMessage::Frame(Box::new(frame)),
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
    let mut last_epoch = None::<u64>;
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
                node_name,
                node,
                latest_seq,
                epoch,
                ..
            } => {
                let epoch_changed = after_seq.is_some() && (epoch.is_none() || epoch != last_epoch);
                last_epoch = epoch;
                if epoch_changed {
                    after_seq = None;
                    continue;
                }
                if after_seq.is_some_and(|seen| seen > latest_seq) {
                    after_seq = None;
                }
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
                    Some(ConnectionMessage::Frame(frame)) => match *frame {
                        EngineServerFrame::Event { seq, event } => {
                            *after_seq = Some(after_seq.map_or(seq, |seen| seen.max(seq)));
                            if events.send(event).is_err() {
                                return false;
                            }
                        }
                        EngineServerFrame::Events { events: batch } => {
                            for (seq, event) in batch {
                                *after_seq = Some(after_seq.map_or(seq, |seen| seen.max(seq)));
                                if events.send(event).is_err() {
                                    return false;
                                }
                            }
                        }
                        EngineServerFrame::CommandAck { id } => {
                            unacked.remove(&id);
                        }
                        EngineServerFrame::Error { message } => {
                            notice(events, NoticeLevel::Error, format!("Remote engine error: {message}"));
                            return true;
                        }
                        EngineServerFrame::HelloOk { .. } | EngineServerFrame::Ping => {}
                    },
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
    use stats_alloc::INSTRUMENTED_SYSTEM;
    use std::sync::atomic::AtomicUsize;

    #[global_allocator]
    static GLOBAL: &stats_alloc::StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;

    fn frame_roundtrip(frame: EngineClientFrame) {
        let bytes = encode_frame(&frame).unwrap();
        assert!(bytes.len() > 4);
    }

    fn test_hub() -> Hub {
        let (commands, _commands_inbox) = mpsc::unbounded_channel();
        let (broadcast, _) = broadcast::channel(CLIENT_QUEUE);
        Hub {
            token: "token".into(),
            node: NodeId::from_u128(81),
            node_name: "ordering".into(),
            epoch: 1,
            next_seq: AtomicU64::new(1),
            session_summary_version: AtomicU64::new(0),
            append_order: Mutex::new(()),
            journal: RwLock::new(Journal::default()),
            broadcast,
            commands,
            processed_commands: RwLock::new(HashMap::new()),
            pending_requests: RwLock::new(RequestResolver::default()),
            restart_requests: Mutex::new(Vec::new()),
            capabilities: RwLock::new(local_capabilities()),
            session_status: RwLock::new(HashMap::new()),
            session_configs: RwLock::new(HashMap::new()),
            turn_queues: RwLock::new(HashMap::new()),
            archive_order: RwLock::new(Vec::new()),
            sessions: RwLock::new(HashSet::new()),
            session_meta: RwLock::new(HashMap::new()),
            session_native: RwLock::new(HashMap::new()),
            pending_handoffs: RwLock::new(HashMap::new()),
            active_handoffs: RwLock::new(HashSet::new()),
            peers: RwLock::new(HashMap::new()),
            accounts: RwLock::new(HashMap::new()),
            account_capabilities: RwLock::new(HashMap::new()),
            usage: RwLock::new(HashMap::new()),
            projects: RwLock::new(HashMap::new()),
            workspace: RwLock::new(None),
            snapshot_ready: AtomicBool::new(false),
            shutdown: Notify::new(),
            stopped: AtomicBool::new(false),
        }
    }

    #[test]
    fn session_replacement_moves_the_shared_queue_in_the_hub() {
        let hub = test_hub();
        let old = SessionId::from_u128(8101);
        let new = SessionMeta {
            id: SessionId::from_u128(8102),
            account: AccountId::from_u128(8103),
            project: ProjectId::from_u128(8104),
            title: "replacement".into(),
            cwd: "/tmp/replacement".into(),
            branch: None,
            updated_at: chrono::Utc::now(),
            archived: false,
            worktree: false,
            parent: None,
        };
        let entry = TurnQueueEntry {
            id: TurnQueueId::from_u128(8105),
            kind: hl_core::TurnQueueKind::Prompt,
            text: "queued across replacement".into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        hub.append_ordered_event(&EngineEvent::TurnQueue {
            session: old,
            entries: vec![entry.clone()],
        })
        .unwrap();
        hub.append_ordered_event(&EngineEvent::SessionConfig {
            session: old,
            config: SessionConfig {
                fast: true,
                ..SessionConfig::default()
            },
        })
        .unwrap();

        hub.append_ordered_event(&EngineEvent::SessionReplaced {
            old,
            new: new.clone(),
        })
        .unwrap();
        hub.append_ordered_event(&EngineEvent::SessionBound {
            session: new.id,
            native_id: "replacement-native".into(),
            resume_session: new.id,
        })
        .unwrap();

        assert_eq!(
            hub.session_native
                .read()
                .unwrap()
                .get(&new.id)
                .map(String::as_str),
            Some("replacement-native")
        );
        assert!(!hub.turn_queues.read().unwrap().contains_key(&old));
        assert_eq!(
            hub.turn_queues.read().unwrap().get(&new.id),
            Some(&vec![entry.clone()])
        );
        assert!(!hub.session_configs.read().unwrap().contains_key(&old));
        assert!(
            hub.session_configs
                .read()
                .unwrap()
                .get(&new.id)
                .is_some_and(|config| config.fast)
        );
        let snapshot = hub.snapshot();
        assert!(
            snapshot
                .turn_queues
                .iter()
                .any(|(session, entries)| *session == new.id
                    && entries.len() == 1
                    && entries[0] == entry)
        );
        assert!(
            snapshot
                .configs
                .iter()
                .any(|(session, config)| *session == new.id && config.fast)
        );
    }

    #[test]
    fn snapshot_events_replace_and_recover_session_configs() {
        let hub = test_hub();
        let session = SessionId::from_u128(8120);
        let config = SessionConfig {
            fast: true,
            ..SessionConfig::default()
        };
        hub.append_ordered_event(&EngineEvent::Snapshot(Snapshot {
            sessions: vec![SessionMeta {
                id: session,
                account: AccountId::from_u128(8121),
                project: ProjectId::from_u128(8122),
                title: "configured".into(),
                cwd: "/tmp/configured".into(),
                branch: None,
                updated_at: chrono::Utc::now(),
                archived: false,
                worktree: false,
                parent: None,
            }],
            configs: vec![(session, config.clone())],
            ..Snapshot::default()
        }))
        .unwrap();

        assert_eq!(
            hub.session_configs.read().unwrap().get(&session),
            Some(&config)
        );
        assert_eq!(hub.snapshot().configs, vec![(session, config)]);

        hub.append_ordered_event(&EngineEvent::SessionRemoved(session))
            .unwrap();
        assert!(!hub.session_configs.read().unwrap().contains_key(&session));
        assert!(hub.snapshot().configs.is_empty());
    }

    #[test]
    fn session_removal_and_replacement_prune_hub_archive_order() {
        let hub = test_hub();
        let s1 = SessionId::from_u128(8201);
        let s2 = SessionId::from_u128(8202);
        let s3 = SessionId::from_u128(8203);
        let s4 = SessionId::from_u128(8204);
        let account = AccountId::from_u128(8205);
        let project = ProjectId::from_u128(8206);

        hub.append_ordered_event(&EngineEvent::ArchiveOrder {
            sessions: vec![s1, s2],
        })
        .unwrap();
        assert_eq!(hub.snapshot().archive_order, vec![s1, s2]);

        hub.append_ordered_event(&EngineEvent::SessionRemoved(s2))
            .unwrap();
        assert_eq!(hub.snapshot().archive_order, vec![s1]);

        hub.append_ordered_event(&EngineEvent::SessionReplaced {
            old: s1,
            new: SessionMeta {
                id: s3,
                account,
                project,
                title: "archived replacement".into(),
                cwd: "/tmp/replacement".into(),
                branch: None,
                updated_at: chrono::Utc::now(),
                archived: true,
                worktree: false,
                parent: None,
            },
        })
        .unwrap();
        assert_eq!(hub.snapshot().archive_order, vec![s3]);

        hub.append_ordered_event(&EngineEvent::SessionReplaced {
            old: s3,
            new: SessionMeta {
                id: s4,
                account,
                project,
                title: "active replacement".into(),
                cwd: "/tmp/replacement".into(),
                branch: None,
                updated_at: chrono::Utc::now(),
                archived: false,
                worktree: false,
                parent: None,
            },
        })
        .unwrap();
        assert!(hub.snapshot().archive_order.is_empty());
    }

    async fn read_replay_server_event<R>(
        stream: &mut R,
        pending: &mut std::collections::VecDeque<(u64, EngineEvent)>,
    ) -> (u64, EngineEvent)
    where
        R: AsyncRead + Unpin,
    {
        if let Some(event) = pending.pop_front() {
            return event;
        }
        loop {
            let payload = tokio::time::timeout(Duration::from_secs(2), read_frame(stream))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match decode_frame::<EngineServerFrame>(&payload).unwrap() {
                EngineServerFrame::Event { seq, event } => return (seq, event),
                EngineServerFrame::Events { events } => {
                    pending.extend(events);
                    if let Some(event) = pending.pop_front() {
                        return event;
                    }
                }
                EngineServerFrame::Ping
                | EngineServerFrame::CommandAck { .. }
                | EngineServerFrame::HelloOk { .. } => {}
                EngineServerFrame::Error { message } => panic!("remote engine error: {message}"),
            }
        }
    }

    #[tokio::test]
    async fn live_writers_gap_fill_contiguous_events_from_the_journal() {
        let hub = test_hub();
        let mut subscription = hub.broadcast.subscribe();
        for index in 0..3 {
            hub.append_ordered_event(&EngineEvent::Notice(Notice {
                level: NoticeLevel::Info,
                text: format!("event {index}"),
            }))
            .unwrap();
        }
        assert!(subscription.try_recv().is_ok());
        assert!(subscription.try_recv().is_ok());
        let (writer, mut frames) = frame_queue(CLIENT_QUEUE_BYTES);
        let (_control_sender, control) = mpsc::unbounded_channel();
        let writer_task = tokio::spawn(write_client(
            writer,
            Arc::new(hub),
            0,
            Vec::new(),
            subscription,
            control,
            HelloOptions {
                include_sessions: true,
                ..HelloOptions::default()
            },
        ));
        let _hello = frames.recv().await.expect("hello frame");
        for expected_seq in 1..=3 {
            let frame = frames.recv().await.expect("contiguous event frame");
            let EngineServerFrame::Event { seq, .. } =
                decode_encoded_frame::<EngineServerFrame>(&frame.bytes).unwrap()
            else {
                panic!("expected an individual event frame");
            };
            assert_eq!(seq, expected_seq);
        }
        writer_task.abort();
    }

    #[tokio::test]
    async fn queued_wire_frames_are_batched_without_added_delay() {
        let (writer, mut queued) = frame_queue(CLIENT_QUEUE_BYTES);
        for index in 0..3 {
            let event = EngineEvent::Notice(Notice {
                level: NoticeLevel::Info,
                text: format!("event {index}"),
            });
            writer
                .send(Arc::new(
                    encode_frame(&EngineServerFrameRef::Event {
                        seq: index + 1,
                        event: &event,
                    })
                    .unwrap(),
                ))
                .unwrap();
        }
        let frames = vec![
            queued.recv().await.unwrap(),
            queued.recv().await.unwrap(),
            queued.recv().await.unwrap(),
        ];
        let batched = batch_wire_frames(&frames);
        assert_eq!(batched.len(), 1);
        let EngineServerFrame::Events { events } =
            decode_encoded_frame::<EngineServerFrame>(&batched[0]).unwrap()
        else {
            panic!("expected a batched event frame");
        };
        assert_eq!(events.len(), 3);
        assert_eq!(
            events.iter().map(|(seq, _)| *seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[tokio::test]
    async fn wire_batching_does_not_cross_acknowledgement_frames() {
        let (writer, mut queued) = frame_queue(CLIENT_QUEUE_BYTES);
        let event = EngineEvent::Notice(Notice {
            level: NoticeLevel::Info,
            text: "event".into(),
        });
        for frame in [
            encode_frame(&EngineServerFrameRef::Event {
                seq: 1,
                event: &event,
            })
            .unwrap(),
            encode_frame(&EngineServerFrame::CommandAck { id: 7 }).unwrap(),
            encode_frame(&EngineServerFrameRef::Event {
                seq: 2,
                event: &event,
            })
            .unwrap(),
        ] {
            writer.send(Arc::new(frame)).unwrap();
        }
        let frames = vec![
            queued.recv().await.unwrap(),
            queued.recv().await.unwrap(),
            queued.recv().await.unwrap(),
        ];
        let batched = batch_wire_frames(&frames);
        assert_eq!(batched.len(), 3);
        assert!(matches!(
            decode_encoded_frame::<EngineServerFrame>(&batched[1]).unwrap(),
            EngineServerFrame::CommandAck { id: 7 }
        ));
    }

    #[tokio::test]
    async fn compressed_wire_frames_can_be_batched_when_small_after_decompression() {
        let (writer, mut queued) = frame_queue(CLIENT_QUEUE_BYTES);
        for index in 0..2 {
            let event = EngineEvent::Agent {
                session: SessionId::from_u128(99),
                event: hl_core::AgentEvent::TextDelta(format!("repeat {index} ").repeat(80)),
            };
            let frame = encode_frame(&EngineServerFrameRef::Event {
                seq: index + 1,
                event: &event,
            })
            .unwrap();
            assert_ne!(
                u32::from_le_bytes(frame[..4].try_into().unwrap()) & FRAME_FLAGS,
                0,
                "test frames should exercise compressed inputs"
            );
            writer.send(Arc::new(frame)).unwrap();
        }
        let frames = vec![queued.recv().await.unwrap(), queued.recv().await.unwrap()];
        let batched = batch_wire_frames(&frames);
        assert_eq!(batched.len(), 1);
        assert!(matches!(
            decode_encoded_frame::<EngineServerFrame>(&batched[0]).unwrap(),
            EngineServerFrame::Events { .. }
        ));
    }

    #[test]
    fn concurrent_appends_keep_the_journal_ordered_and_searchable() {
        let hub = Arc::new(test_hub());
        const WORKERS: usize = 8;
        const EVENTS_PER_WORKER: usize = 48;
        std::thread::scope(|scope| {
            for worker in 0..WORKERS {
                let hub = Arc::clone(&hub);
                scope.spawn(move || {
                    for index in 0..EVENTS_PER_WORKER {
                        hub.append_ordered_event(&EngineEvent::Notice(Notice {
                            level: NoticeLevel::Info,
                            text: format!("worker-{worker}-{index}"),
                        }))
                        .unwrap();
                    }
                });
            }
        });
        let journal = hub.journal.read().unwrap();
        let seqs: Vec<_> = journal.entries.iter().map(|entry| entry.seq).collect();
        assert_eq!(seqs.len(), WORKERS * EVENTS_PER_WORKER);
        assert!(seqs.windows(2).all(|pair| pair[0] < pair[1]));
        for seq in 1..=(WORKERS * EVENTS_PER_WORKER) as u64 {
            assert!(journal.get(seq).is_some(), "missing journal sequence {seq}");
        }
    }

    #[test]
    fn lz4_frame_claiming_huge_size_is_rejected_before_decompression() {
        let mut payload = u32::MAX.to_le_bytes().to_vec();
        payload.push(0);
        assert!(decompress_frame_payload_with_limit(FRAME_COMPRESSED_LZ4, payload, 1024).is_err());
        assert!(decompress_frame_payload_with_limit(FRAME_COMPRESSED_LZ4, vec![1], 1024).is_err());
    }

    #[test]
    fn observed_load_includes_account_quota_freshness() {
        let first = NodeLoad {
            accounts: vec![hl_core::NodeAccountStatus {
                slug: "codex-main".into(),
                provider: "codex".into(),
                quota_headroom_pct: Some(80.0),
            }],
            ..NodeLoad::default()
        };
        let mut second = first.clone();
        assert!(same_observed_load(&first, &second));
        second.accounts[0].quota_headroom_pct = Some(70.0);
        assert!(!same_observed_load(&first, &second));
        second.accounts[0].quota_headroom_pct = None;
        assert!(!same_observed_load(&first, &second));
        second.accounts[0].quota_headroom_pct = Some(80.0);
    }

    #[test]
    fn observed_load_omits_signed_out_accounts_but_keeps_exhausted_accounts() {
        let hub = test_hub();
        let account = Account {
            id: AccountId::from_u128(82),
            provider: ProviderId::Codex,
            label: "main".into(),
            identity: None,
            profile: hl_core::Profile::Adopted,
            login: Vec::new(),
            removable: false,
        };
        hub.accounts
            .write()
            .unwrap()
            .insert(account.id, account.clone());
        hub.usage
            .write()
            .unwrap()
            .insert(account.id, UsageState::SignedOut);

        let load = hub.load();
        assert!(load.accounts.is_empty());
        assert!(!load.provider_headroom.contains_key("codex"));

        hub.usage.write().unwrap().insert(
            account.id,
            UsageState::Fresh(vec![hl_core::UsageWindow {
                label: "5h".into(),
                used_pct: 100.0,
                resets_at: None,
            }]),
        );
        let load = hub.load();
        assert_eq!(load.accounts.len(), 1);
        assert_eq!(load.accounts[0].quota_headroom_pct, Some(0.0));
        assert_eq!(load.provider_headroom.get("codex"), Some(&0.0));
    }

    #[test]
    fn advertised_providers_omit_only_signed_out_accounts() {
        let account = Account {
            id: AccountId::from_u128(83),
            provider: ProviderId::Codex,
            label: "main".into(),
            identity: None,
            profile: hl_core::Profile::Adopted,
            login: Vec::new(),
            removable: false,
        };
        let installed = HashSet::from(["codex".to_owned()]);
        let mut usage = HashMap::new();
        let accounts = [account.clone()];
        assert_eq!(
            advertised_provider_slugs(accounts.iter(), &installed, &usage),
            vec!["codex"]
        );

        usage.insert(account.id, UsageState::SignedOut);
        assert!(advertised_provider_slugs(accounts.iter(), &installed, &usage).is_empty());

        usage.insert(
            account.id,
            UsageState::Unavailable("quota probe unavailable".into()),
        );
        assert_eq!(
            advertised_provider_slugs(accounts.iter(), &installed, &usage),
            vec!["codex"]
        );
    }

    #[test]
    fn usage_headroom_uses_the_most_constraining_window() {
        let usage = UsageState::Fresh(vec![
            hl_core::UsageWindow {
                label: "5h".into(),
                used_pct: 20.0,
                resets_at: None,
            },
            hl_core::UsageWindow {
                label: "week".into(),
                used_pct: 70.0,
                resets_at: None,
            },
        ]);
        assert_eq!(usage.quota_headroom_pct(), Some(30.0));
        assert_eq!(UsageState::SignedOut.quota_headroom_pct(), Some(0.0));
    }

    #[test]
    fn adjacent_agent_deltas_coalesce_without_crossing_sessions() {
        let session = hl_core::SessionId::from_u128(60);
        let other = hl_core::SessionId::from_u128(61);
        let mut first = EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta("hello".into()),
        };
        let matching = EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta(" world".into()),
        };
        assert!(coalesce_delta_events(&mut first, &matching));
        assert!(matches!(
            &first,
            EngineEvent::Agent {
                event: AgentEvent::TextDelta(text),
                ..
            } if text == "hello world"
        ));
        let different = EngineEvent::Agent {
            session: other,
            event: AgentEvent::TextDelta("other".into()),
        };
        assert!(!coalesce_delta_events(&mut first, &different));
        let thought = EngineEvent::Agent {
            session,
            event: AgentEvent::ThoughtDelta("thought".into()),
        };
        assert!(!coalesce_delta_events(&mut first, &thought));
    }

    #[test]
    fn consecutive_state_updates_keep_only_the_latest() {
        let session = hl_core::SessionId::from_u128(62);
        let first = EngineEvent::TokenUsage {
            session,
            usage: hl_core::TokenUsage::default(),
        };
        let next = EngineEvent::TokenUsage {
            session,
            usage: hl_core::TokenUsage {
                output_tokens: 10,
                ..hl_core::TokenUsage::default()
            },
        };
        assert!(superseded_by_next(&first, &next));
        let status = EngineEvent::SessionStatus {
            session,
            status: SessionStatus::Running,
        };
        assert!(!superseded_by_next(&first, &status));
    }

    #[test]
    fn full_queue_state_does_not_supersede_incremental_acknowledgements() {
        let session = SessionId::from_u128(9906);
        let changes = EngineEvent::TurnQueueChanges {
            session,
            changes: vec![TurnQueueChange::Settled {
                id: hl_core::TurnQueueId::from_u128(9907),
            }],
        };
        let full = EngineEvent::TurnQueue {
            session,
            entries: Vec::new(),
        };
        assert!(!superseded_by_next(&changes, &full));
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
                    Arc::new(JournalEntry::new(seq, Arc::new(vec![seq as u8]))),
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
                Arc::new(JournalEntry::new(seq, Arc::new(vec![seq as u8]))),
                false,
                CriticalJournalAction::None,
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
                    Arc::new(JournalEntry::new(seq, Arc::new(vec![seq as u8]))),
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
    async fn late_clients_replay_incremental_queue_work_as_one_full_state() {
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
            NodeId::from_u128(10),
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
        let mut first_client = connect("first");
        engine_outbox
            .send(EngineEvent::Snapshot(Snapshot::default()))
            .unwrap();
        assert!(receive_snapshot(&mut first_client).await);
        let session = SessionId::from_u128(99);
        let entry = |index: u128, text: &str| TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(index),
            kind: hl_core::TurnQueueKind::Prompt,
            text: text.into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let first = entry(1, "first");
        let second = entry(2, "second");
        engine_outbox
            .send(EngineEvent::TurnQueue {
                session,
                entries: vec![first.clone()],
            })
            .unwrap();
        engine_outbox
            .send(EngineEvent::TurnQueueChanges {
                session,
                changes: vec![TurnQueueChange::Enqueued {
                    entry: second.clone(),
                }],
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = first_client.events.recv().await {
                if matches!(event, EngineEvent::TurnQueueChanges { .. }) {
                    break;
                }
            }
        })
        .await
        .unwrap();

        let mut late = connect("late");
        assert!(receive_snapshot(&mut late).await);
        let event = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(event) = late.events.recv().await {
                if matches!(
                    event,
                    EngineEvent::TurnQueue { .. } | EngineEvent::TurnQueueChanges { .. }
                ) {
                    return event;
                }
            }
            panic!("late client did not receive queue state")
        })
        .await
        .unwrap();
        assert!(matches!(
            event,
            EngineEvent::TurnQueue { entries, .. }
                if entries == vec![first, second]
        ));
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
    fn version_one_journals_are_discarded_on_upgrade() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        std::fs::write(&path, b"HLENJRN1legacy-incompatible-frames").unwrap();

        let journal = Journal::load(&path).unwrap();
        assert_eq!(journal.latest_seq(), 0);
        assert!(journal.entries.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), JOURNAL_MAGIC);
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
            .push_with_flush(
                Arc::new(JournalEntry::new(1, frame(1))),
                false,
                false,
                CriticalJournalAction::TrackBase,
            )
            .unwrap();
        drop(journal);

        let mut journal = Journal::load(&path).unwrap();
        assert_eq!(journal.latest_seq(), 1);
        assert_eq!(journal.replay(None).len(), 1);
        journal
            .push_with_flush(
                Arc::new(JournalEntry::new(2, frame(2))),
                true,
                false,
                CriticalJournalAction::TrackBase,
            )
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        assert_eq!(journal.latest_seq(), 2);
        assert_eq!(journal.replay(None).len(), 1);
        assert_eq!(journal.replay(Some(1)).len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn daemon_root_lock_rejects_a_second_daemon() {
        let temp = tempfile::tempdir().unwrap();
        let _first = lock_daemon_root(temp.path()).unwrap();
        assert!(lock_daemon_root(temp.path()).is_err());
    }

    #[test]
    fn legacy_token_usage_journal_frames_are_repaired_on_load() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(9101);
        let usage_frame = encode_frame(&EngineServerFrame::Event {
            seq: 1,
            event: EngineEvent::TokenUsage {
                session,
                usage: hl_core::TokenUsage {
                    input_tokens: 10,
                    output_tokens: 20,
                    cache_read_tokens: 30,
                    cache_write_tokens: 40,
                    context_window: 50,
                    cost_usd: None,
                    reasoning_tokens: None,
                },
            },
        })
        .unwrap();
        let mut legacy_usage_frame = usage_frame.clone();
        let header = u32::from_le_bytes(legacy_usage_frame[..4].try_into().unwrap());
        assert_eq!(header & FRAME_FLAGS, 0);
        let legacy_len = (header - 1).to_le_bytes();
        legacy_usage_frame[..4].copy_from_slice(&legacy_len);
        legacy_usage_frame.remove(legacy_usage_frame.len() - 10);
        assert!(decode_encoded_frame::<EngineServerFrame>(&legacy_usage_frame).is_err());
        let modern_session = SessionId::from_u128(9102);
        let modern_usage_frame = encode_frame(&EngineServerFrame::Event {
            seq: 2,
            event: EngineEvent::TokenUsage {
                session: modern_session,
                usage: hl_core::TokenUsage {
                    input_tokens: 15,
                    output_tokens: 25,
                    cache_read_tokens: 35,
                    cache_write_tokens: 45,
                    context_window: 55,
                    cost_usd: Some(0.12),
                    reasoning_tokens: Some(7),
                },
            },
        })
        .unwrap();
        let snapshot_frame = encode_frame(&EngineServerFrame::Event {
            seq: 3,
            event: EngineEvent::Snapshot(Snapshot::default()),
        })
        .unwrap();

        let mut bytes = JOURNAL_MAGIC.to_vec();
        for (seq, frame) in [
            (1u64, legacy_usage_frame),
            (2u64, modern_usage_frame),
            (3u64, snapshot_frame),
        ] {
            bytes.extend_from_slice(&seq.to_le_bytes());
            bytes.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            bytes.push(JOURNAL_RECORD_ORDINARY);
            bytes.push(0);
            bytes.extend_from_slice(&[0; 2]);
            bytes.extend_from_slice(&frame);
        }
        std::fs::write(&path, bytes).unwrap();

        let journal = Journal::load(&path).unwrap();
        assert_eq!(journal.latest_seq(), 3);
        let replay = journal.replay(None);
        assert_eq!(replay.len(), 3);
        let Ok(EngineServerFrame::Event {
            event: EngineEvent::TokenUsage { usage, .. },
            ..
        }) = decode_encoded_frame::<EngineServerFrame>(&replay[0].frame)
        else {
            panic!("expected a repaired token usage frame");
        };
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 20);
        assert_eq!(usage.cache_read_tokens, 30);
        assert_eq!(usage.cache_write_tokens, 40);
        assert_eq!(usage.context_window, 50);
        assert_eq!(usage.reasoning_tokens, None);

        let Ok(EngineServerFrame::Event {
            event: EngineEvent::TokenUsage { usage: modern, .. },
            ..
        }) = decode_encoded_frame::<EngineServerFrame>(&replay[1].frame)
        else {
            panic!("expected a modern token usage frame");
        };
        assert_eq!(modern.output_tokens, 25);
        assert_eq!(modern.reasoning_tokens, Some(7));
        assert_eq!(modern.other_output_tokens(), 18);
    }

    #[test]
    fn legacy_protocol_journal_frames_migrate_instead_of_truncating_replay() {
        fn legacy_frame(seq: u64, event: EngineEvent, strip: usize) -> Vec<u8> {
            let mut encoded = encode_frame(&EngineServerFrame::Event { seq, event }).unwrap();
            let header = u32::from_le_bytes(encoded[..4].try_into().unwrap());
            assert_eq!(
                header & FRAME_FLAGS,
                0,
                "test frames should be uncompressed"
            );
            let length = (header & !FRAME_FLAGS) as usize - strip;
            encoded.truncate(4 + length);
            encoded[..4].copy_from_slice(&(length as u32).to_le_bytes());
            assert!(decode_encoded_frame::<EngineServerFrame>(&encoded).is_err());
            encoded
        }

        let session = SessionId::from_u128(9201);
        let snapshot = legacy_frame(1, EngineEvent::Snapshot(Snapshot::default()), 8);
        let config = legacy_frame(
            2,
            EngineEvent::SessionConfig {
                session,
                config: SessionConfig::default(),
            },
            1,
        );
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let mut bytes = JOURNAL_MAGIC.to_vec();
        for (seq, frame, flags, tag) in [
            (
                1_u64,
                &snapshot,
                JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_BASE,
                1,
            ),
            (2_u64, &config, JOURNAL_RECORD_ORDINARY, 0),
        ] {
            bytes.extend_from_slice(&seq.to_le_bytes());
            bytes.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&[flags, tag, 0, 0]);
            bytes.extend_from_slice(frame);
        }
        std::fs::write(&path, bytes).unwrap();

        let journal = Journal::load(&path).unwrap();

        assert!(journal.starts_with_snapshot());
        assert_eq!(journal.latest_seq(), 2);
        assert_eq!(journal.replay(None).len(), 2);
        for entry in journal.replay(None) {
            assert!(decode_encoded_frame::<EngineServerFrame>(&entry.frame).is_ok());
        }
    }

    #[test]
    fn request_resolver_rebuilds_pending_requests_from_the_journal() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(77);
        let frame = |seq: u64, event: EngineEvent| {
            Arc::new(encode_frame(&EngineServerFrame::Event { seq, event }).unwrap())
        };
        let mut journal = Journal::load(&path).unwrap();
        for (seq, event) in [
            (
                1,
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::PermissionRequest {
                        id: RequestId::new("restart-permission"),
                        tool_call: None,
                        title: "Run tests".into(),
                        detail: None,
                        options: vec![hl_core::PermissionOption {
                            id: "allow-once".into(),
                            label: "Allow".into(),
                            kind: hl_core::PermissionKind::AllowOnce,
                        }],
                    },
                },
            ),
            (
                2,
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::QuestionRequest {
                        id: RequestId::new("restart-question"),
                        title: "Pick".into(),
                        questions: vec![hl_core::AgentQuestion {
                            header: "Strategy".into(),
                            question: "Which strategy?".into(),
                            options: Vec::new(),
                            multi_select: false,
                        }],
                    },
                },
            ),
            (
                3,
                EngineEvent::Agent {
                    session,
                    event: AgentEvent::PermissionResolved {
                        id: RequestId::new("restart-permission"),
                        option: "allow-once".into(),
                    },
                },
            ),
            (
                4,
                EngineEvent::Agent {
                    session: SessionId::from_u128(78),
                    event: AgentEvent::QuestionRequest {
                        id: RequestId::new("removed-session-question"),
                        title: "Pick".into(),
                        questions: vec![hl_core::AgentQuestion {
                            header: "Removed".into(),
                            question: "Which strategy?".into(),
                            options: Vec::new(),
                            multi_select: false,
                        }],
                    },
                },
            ),
            (5, EngineEvent::SessionRemoved(SessionId::from_u128(78))),
        ] {
            let critical_action = critical_journal_action(&event);
            journal
                .push_with_flush(
                    Arc::new(JournalEntry::new(seq, frame(seq, event))),
                    false,
                    false,
                    critical_action,
                )
                .unwrap();
        }
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        let mut resolver = replay_request_resolver(&journal);
        assert_eq!(resolver.pending_len(), 1);
        let answers = vec![("Strategy".to_owned(), "Linear".to_owned())];
        assert!(resolver.accept_question_response(
            session,
            &RequestId::new("restart-question"),
            &answers,
        ));
        assert_eq!(resolver.pending_len(), 0);
    }

    fn journal_test_frame(seq: u64, event: EngineEvent) -> Arc<JournalEntry> {
        Arc::new(JournalEntry::new(
            seq,
            Arc::new(encode_frame(&EngineServerFrame::Event { seq, event }).unwrap()),
        ))
    }

    fn journal_test_question(session: SessionId, request: &str) -> EngineEvent {
        EngineEvent::Agent {
            session,
            event: AgentEvent::QuestionRequest {
                id: RequestId::new(request),
                title: "Pick".into(),
                questions: vec![hl_core::AgentQuestion {
                    header: "Strategy".into(),
                    question: "Which strategy?".into(),
                    options: Vec::new(),
                    multi_select: false,
                }],
            },
        }
    }

    #[test]
    fn arbitration_requests_survive_journal_window_eviction() {
        let session = SessionId::from_u128(91);
        let request_event = journal_test_question(session, "evicted-question");
        let mut journal = Journal::default();
        journal
            .push_with_flush(
                journal_test_frame(1, request_event.clone()),
                false,
                false,
                critical_journal_action(&request_event),
            )
            .unwrap();
        for seq in 2..=JOURNAL_EVENT_LIMIT as u64 + 1 {
            let event = EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(format!("output {seq}")),
            };
            journal.push(journal_test_frame(seq, event), false).unwrap();
        }
        assert!(
            journal.entries.iter().all(|entry| entry.seq != 1),
            "the test setup must evict the original request"
        );
        assert!(
            journal
                .retained_entries()
                .iter()
                .any(|entry| entry.seq == 1)
        );
        let mut resolver = replay_request_resolver(&journal);
        let answers = vec![("Strategy".to_owned(), "Linear".to_owned())];
        assert!(resolver.accept_question_response(
            session,
            &RequestId::new("evicted-question"),
            &answers,
        ));

        let ended = EngineEvent::Agent {
            session,
            event: AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        };
        journal
            .push_with_flush(
                journal_test_frame(JOURNAL_EVENT_LIMIT as u64 + 2, ended.clone()),
                false,
                false,
                critical_journal_action(&ended),
            )
            .unwrap();
        assert!(journal.critical_entries.is_empty());
        assert!(
            journal
                .retained_entries()
                .iter()
                .all(|entry| entry.seq != 1)
        );
    }

    #[test]
    fn journal_retains_snapshot_base_without_duplicate_replay() {
        let mut journal = Journal::default();
        let snapshot_event = EngineEvent::Snapshot(Snapshot::default());
        journal.push_in_memory(
            journal_test_frame(1, snapshot_event.clone()),
            true,
            critical_journal_action(&snapshot_event),
        );
        let session = SessionId::from_u128(97);
        let request_event = journal_test_question(session, "base-order-question");
        journal.push_in_memory(
            journal_test_frame(2, request_event.clone()),
            false,
            critical_journal_action(&request_event),
        );
        assert_eq!(
            journal
                .retained_entries()
                .iter()
                .filter(|entry| entry.seq == 1)
                .count(),
            1
        );
        for seq in 3..=(JOURNAL_EVENT_LIMIT as u64 + 3) {
            journal.push_in_memory(
                journal_test_frame(
                    seq,
                    EngineEvent::Agent {
                        session,
                        event: AgentEvent::TextDelta(format!("transcript output {seq}")),
                    },
                ),
                false,
                CriticalJournalAction::None,
            );
        }
        assert!(journal.entries.iter().all(|entry| entry.seq != 1));
        let replay = journal.replay(None);
        assert_eq!(replay.first().map(|entry| entry.seq), Some(1));
        assert_eq!(replay.iter().filter(|entry| entry.seq == 1).count(), 1);
        assert_eq!(replay.iter().filter(|entry| entry.seq == 2).count(), 1);
    }

    #[test]
    fn hub_replay_preserves_base_order_for_evicted_arbitration_requests() {
        let hub = test_hub();
        hub.snapshot_ready.store(true, Ordering::Relaxed);
        let session = SessionId::from_u128(98);
        {
            let mut journal = hub.journal.write().unwrap();
            let snapshot_event = EngineEvent::Snapshot(Snapshot::default());
            journal.push_in_memory(
                journal_test_frame(1, snapshot_event.clone()),
                true,
                critical_journal_action(&snapshot_event),
            );
            let request_event = journal_test_question(session, "hub-base-order-question");
            journal.push_in_memory(
                journal_test_frame(2, request_event.clone()),
                false,
                critical_journal_action(&request_event),
            );
            for seq in 3..=(JOURNAL_EVENT_LIMIT as u64 + 3) {
                journal.push_in_memory(
                    journal_test_frame(
                        seq,
                        EngineEvent::Agent {
                            session,
                            event: AgentEvent::TextDelta(format!("hub output {seq}")),
                        },
                    ),
                    false,
                    CriticalJournalAction::None,
                );
            }
        }
        hub.session_meta.write().unwrap().insert(
            session,
            SessionMeta {
                id: session,
                account: AccountId::from_u128(1),
                project: ProjectId::from_u128(2),
                title: "current session".into(),
                cwd: PathBuf::from("/tmp/current-session"),
                branch: None,
                updated_at: chrono::Utc::now(),
                archived: false,
                worktree: false,
                parent: None,
            },
        );
        let (_, replay) = hub.replay(None).unwrap();
        assert_eq!(replay.first().map(|entry| entry.seq), Some(1));
        assert_eq!(replay.iter().filter(|entry| entry.seq == 1).count(), 1);
        assert_eq!(replay.iter().filter(|entry| entry.seq == 2).count(), 1);
        assert!(
            replay
                .windows(2)
                .all(|entries| entries[0].seq < entries[1].seq),
            "client replay sequence numbers must stay ordered and unique"
        );
        assert!(Journal::is_snapshot_entry(&replay[0]));
        let Ok(EngineServerFrame::Event {
            event: EngineEvent::Snapshot(snapshot),
            ..
        }) = decode_encoded_frame::<EngineServerFrame>(&replay[0].frame)
        else {
            panic!("expected a current replacement snapshot");
        };
        assert!(snapshot.sessions.iter().any(|meta| meta.id == session));
    }

    #[test]
    fn overflowed_critical_recovery_still_applies_session_clears() {
        let mut journal = Journal::default();
        let session = SessionId::from_u128(101);
        let request = journal_test_question(session, "overflow-cleared-question");
        journal.push_in_memory(
            journal_test_frame(1, request.clone()),
            false,
            critical_journal_action(&request),
        );
        journal.critical_overflowed = true;
        let ended = EngineEvent::Agent {
            session,
            event: AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        };
        journal.push_in_memory(
            journal_test_frame(2, ended.clone()),
            false,
            critical_journal_action(&ended),
        );
        assert!(journal.critical_entries.is_empty());
        assert_eq!(replay_request_resolver(&journal).pending_len(), 0);
        assert!(replay_open_request_frames(&journal).is_empty());
    }

    #[test]
    fn first_snapshot_replays_recovered_open_requests_once() {
        let hub = test_hub();
        let session = SessionId::from_u128(100);
        let request_event = journal_test_question(session, "restart-open-question");
        hub.restart_requests
            .lock()
            .unwrap()
            .push(journal_test_frame(1, request_event));
        let meta = SessionMeta {
            id: session,
            account: AccountId::from_u128(1),
            project: ProjectId::from_u128(2),
            title: "recovered session".into(),
            cwd: PathBuf::from("/tmp/recovered-session"),
            branch: None,
            updated_at: chrono::Utc::now(),
            archived: false,
            worktree: false,
            parent: None,
        };
        let snapshot = EngineEvent::Snapshot(Snapshot {
            sessions: vec![meta],
            ..Snapshot::default()
        });
        append_coalesced_event(&hub, &snapshot);
        let replay = hub.journal.read().unwrap().replay(None);
        assert_eq!(
            replay.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(matches!(
            decode_encoded_frame::<EngineServerFrame>(&replay[1].frame),
            Ok(EngineServerFrame::Event {
                event: EngineEvent::Agent {
                    event: AgentEvent::QuestionRequest { .. },
                    ..
                },
                ..
            })
        ));
        assert_eq!(hub.pending_requests.read().unwrap().pending_len(), 1);
        assert!(hub.restart_requests.lock().unwrap().is_empty());
    }

    #[test]
    fn oversized_snapshot_base_disables_out_of_order_critical_replay() {
        let session = SessionId::from_u128(99);
        let mut journal = Journal::default();
        journal.push_in_memory(
            Arc::new(JournalEntry::new(
                1,
                Arc::new(vec![0; JOURNAL_CRITICAL_BYTE_LIMIT + 1]),
            )),
            true,
            CriticalJournalAction::TrackBase,
        );
        let request_event = journal_test_question(session, "oversized-base-question");
        journal.push_in_memory(
            journal_test_frame(2, request_event.clone()),
            false,
            critical_journal_action(&request_event),
        );
        for seq in 3..=(JOURNAL_EVENT_LIMIT as u64 + 3) {
            journal.push_in_memory(
                journal_test_frame(
                    seq,
                    EngineEvent::Agent {
                        session,
                        event: AgentEvent::TextDelta(format!("oversized base output {seq}")),
                    },
                ),
                false,
                CriticalJournalAction::None,
            );
        }
        assert!(journal.entries.iter().all(|entry| entry.seq != 2));
        assert!(
            journal
                .retained_entries()
                .iter()
                .any(|entry| entry.seq == 2)
        );
        assert!(journal.replay(None).iter().all(|entry| entry.seq != 2));
    }

    #[test]
    fn compacted_journal_retains_evicted_arbitration_requests_after_reload() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(92);
        let request_event = journal_test_question(session, "compaction-question");
        let mut journal = Journal::load(&path).unwrap();
        journal
            .push_with_flush(
                journal_test_frame(1, request_event.clone()),
                false,
                false,
                critical_journal_action(&request_event),
            )
            .unwrap();
        for seq in 2..=JOURNAL_EVENT_LIMIT as u64 + 1 {
            let event = EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta(format!("output {seq}")),
            };
            journal.push(journal_test_frame(seq, event), false).unwrap();
        }
        assert!(
            journal.entries.iter().all(|entry| entry.seq != 1),
            "the test setup must evict the original request"
        );
        let retained = journal.retained_records();
        journal
            .storage
            .as_mut()
            .unwrap()
            .compact(&retained)
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        assert!(journal.entries.iter().all(|entry| entry.seq != 1));
        assert!(
            journal
                .retained_entries()
                .iter()
                .any(|entry| entry.seq == 1)
        );
        let mut resolver = replay_request_resolver(&journal);
        let answers = vec![("Strategy".to_owned(), "Linear".to_owned())];
        assert!(resolver.accept_question_response(
            session,
            &RequestId::new("compaction-question"),
            &answers,
        ));
    }

    #[test]
    fn legacy_snapshot_journal_entries_upgrade_without_truncating_later_records() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let snapshot = hl_core::Snapshot {
            projects: vec![Project {
                id: ProjectId::from_u128(960),
                root: "/tmp/project".into(),
                name: "project".into(),
            }],
            ..hl_core::Snapshot::default()
        };
        let current = encode_frame(&EngineServerFrame::Event {
            seq: 1,
            event: EngineEvent::Snapshot(snapshot.clone()),
        })
        .unwrap();
        let payload = decode_encoded_payload(&current).unwrap();
        let legacy_payload = payload[..payload.len() - 8].to_vec();
        let legacy = encode_payload_frame(legacy_payload).unwrap();
        assert!(decode_encoded_frame::<EngineServerFrame>(&legacy).is_err());
        let session = SessionId::from_u128(961);
        let question =
            journal_test_frame(2, journal_test_question(session, "after-legacy-snapshot"));
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(JOURNAL_MAGIC).unwrap();
            for (seq, frame, flags, tag) in [
                (
                    1_u64,
                    legacy.as_slice(),
                    JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_BASE,
                    1,
                ),
                (
                    2_u64,
                    question.frame.as_slice(),
                    JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_CRITICAL,
                    2,
                ),
            ] {
                file.write_all(&seq.to_le_bytes()).unwrap();
                file.write_all(&(frame.len() as u32).to_le_bytes()).unwrap();
                file.write_all(&[flags, tag, 0, 0]).unwrap();
                file.write_all(frame).unwrap();
            }
        }

        let journal = Journal::load(&path).unwrap();

        assert!(journal.starts_with_snapshot());
        assert!(journal.get(1).is_some());
        assert!(journal.get(2).is_some());
        assert!(
            journal
                .critical_entries
                .iter()
                .any(|critical| critical.entry.seq == 2)
        );
        let upgraded =
            decode_encoded_frame::<EngineServerFrame>(&journal.get(1).unwrap().frame).unwrap();
        let EngineServerFrame::Event {
            event: EngineEvent::Snapshot(recovered),
            ..
        } = upgraded
        else {
            panic!("expected the recovered base snapshot");
        };
        assert_eq!(recovered.projects, snapshot.projects);
        assert!(recovered.archive_order.is_empty());
    }

    #[test]
    fn legacy_snapshot_journal_entries_upgrade_in_version_two_and_three_journals() {
        for format in [JournalStorageFormat::V2, JournalStorageFormat::V3] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("events.journal");
            let snapshot = hl_core::Snapshot {
                projects: vec![Project {
                    id: ProjectId::from_u128(962),
                    root: "/tmp/project".into(),
                    name: "project".into(),
                }],
                ..hl_core::Snapshot::default()
            };
            let current = encode_frame(&EngineServerFrame::Event {
                seq: 1,
                event: EngineEvent::Snapshot(snapshot),
            })
            .unwrap();
            let payload = decode_encoded_payload(&current).unwrap();
            let missing = if format == JournalStorageFormat::V2 {
                17
            } else {
                8
            };
            let legacy_payload = payload[..payload.len() - missing].to_vec();
            let legacy = encode_payload_frame(legacy_payload).unwrap();
            let session = SessionId::from_u128(963);
            let question =
                journal_test_frame(2, journal_test_question(session, "after-legacy-snapshot"));
            {
                let mut file = std::fs::File::create(&path).unwrap();
                file.write_all(match format {
                    JournalStorageFormat::V2 => JOURNAL_MAGIC_V2,
                    JournalStorageFormat::V3 => JOURNAL_MAGIC_V3,
                    JournalStorageFormat::V4 => JOURNAL_MAGIC,
                })
                .unwrap();
                file.write_all(&1_u64.to_le_bytes()).unwrap();
                file.write_all(&(legacy.len() as u32).to_le_bytes())
                    .unwrap();
                if format == JournalStorageFormat::V3 {
                    file.write_all(&[JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_BASE, 0, 0, 0])
                        .unwrap();
                }
                file.write_all(&legacy).unwrap();
                file.write_all(&2_u64.to_le_bytes()).unwrap();
                file.write_all(&(question.frame.len() as u32).to_le_bytes())
                    .unwrap();
                if format == JournalStorageFormat::V3 {
                    file.write_all(&[JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_CRITICAL, 0, 0, 0])
                        .unwrap();
                }
                file.write_all(&question.frame).unwrap();
            }

            let journal = Journal::load(&path).unwrap();

            assert!(journal.starts_with_snapshot(), "{format:?} lost its base");
            assert!(journal.get(1).is_some(), "{format:?} lost the snapshot");
            assert!(
                journal.get(2).is_some(),
                "{format:?} truncated later records"
            );
            assert!(
                journal
                    .critical_entries
                    .iter()
                    .any(|critical| critical.entry.seq == 2),
                "{format:?} lost the later critical record"
            );
        }
    }

    #[test]
    fn version_two_journals_still_load_and_append() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(94);
        let request_event = journal_test_question(session, "v2-question");
        let first = journal_test_frame(1, request_event.clone());
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(JOURNAL_MAGIC_V2).unwrap();
            file.write_all(&first.seq.to_le_bytes()).unwrap();
            file.write_all(&(first.frame.len() as u32).to_le_bytes())
                .unwrap();
            file.write_all(&first.frame).unwrap();
        }

        let mut journal = Journal::load(&path).unwrap();
        assert_eq!(
            journal.storage.as_ref().unwrap().format,
            JournalStorageFormat::V2
        );
        assert!(
            journal
                .critical_entries
                .iter()
                .any(|critical| critical.entry.seq == 1)
        );
        let second_event = EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta("after migration".into()),
        };
        journal
            .push_with_flush(
                journal_test_frame(2, second_event),
                false,
                true,
                CriticalJournalAction::None,
            )
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        assert!(journal.get(1).is_some());
        assert!(journal.get(2).is_some());
        assert!(
            journal
                .critical_entries
                .iter()
                .any(|critical| critical.entry.seq == 1)
        );
    }

    #[test]
    fn version_three_journals_still_load_and_append() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(95);
        let request_event = journal_test_question(session, "v3-question");
        let first = journal_test_frame(1, request_event.clone());
        {
            let mut file = std::fs::File::create(&path).unwrap();
            file.write_all(JOURNAL_MAGIC_V3).unwrap();
            file.write_all(&first.seq.to_le_bytes()).unwrap();
            file.write_all(&(first.frame.len() as u32).to_le_bytes())
                .unwrap();
            file.write_all(&[JOURNAL_RECORD_ORDINARY | JOURNAL_RECORD_CRITICAL, 0, 0, 0])
                .unwrap();
            file.write_all(&first.frame).unwrap();
        }

        let mut journal = Journal::load(&path).unwrap();
        assert_eq!(
            journal.storage.as_ref().unwrap().format,
            JournalStorageFormat::V3
        );
        assert!(
            journal
                .critical_entries
                .iter()
                .any(|critical| critical.entry.seq == 1)
        );
        journal
            .push_with_flush(
                journal_test_frame(2, EngineEvent::SessionRemoved(session)),
                false,
                true,
                CriticalJournalAction::Clear(session),
            )
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        assert!(journal.get(1).is_some());
        assert!(journal.get(2).is_some());
        assert!(journal.critical_entries.is_empty());
    }

    #[test]
    fn persistent_journal_reloads_critical_session_clears() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(93);
        let request_event = journal_test_question(session, "cleared-after-reload");
        let clear_event = EngineEvent::Agent {
            session,
            event: AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        };
        let mut journal = Journal::load(&path).unwrap();
        journal
            .push_with_flush(
                journal_test_frame(1, request_event.clone()),
                false,
                false,
                critical_journal_action(&request_event),
            )
            .unwrap();
        journal
            .push_with_flush(
                journal_test_frame(2, clear_event.clone()),
                false,
                false,
                critical_journal_action(&clear_event),
            )
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        assert_eq!(replay_request_resolver(&journal).pending_len(), 0);
    }

    #[test]
    fn compacted_journal_reload_preserves_the_ordinary_window_boundary() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(93);
        let request_event = journal_test_question(session, "boundary-question");
        let mut journal = Journal::load(&path).unwrap();
        journal
            .push_with_flush(
                journal_test_frame(1, request_event.clone()),
                false,
                false,
                critical_journal_action(&request_event),
            )
            .unwrap();
        let mut seq = 2_u64;
        while journal.entries.front().is_some_and(|entry| entry.seq == 1) && seq < 6_000 {
            let mut frame = vec![0_u8; 5_000];
            frame[..8].copy_from_slice(&seq.to_le_bytes());
            journal
                .push(Arc::new(JournalEntry::new(seq, Arc::new(frame))), false)
                .unwrap();
            seq += 1;
        }
        assert!(
            journal.entries.iter().all(|entry| entry.seq != 1),
            "the test setup must evict the original request"
        );
        assert!(
            journal.entries.len() < JOURNAL_EVENT_LIMIT,
            "the byte-limited window must leave spare event slots for this regression"
        );
        let ordinary_before: Vec<u64> = journal.entries.iter().map(|entry| entry.seq).collect();
        let retained = journal.retained_records();
        journal
            .storage
            .as_mut()
            .unwrap()
            .compact(&retained)
            .unwrap();
        drop(journal);

        let journal = Journal::load(&path).unwrap();
        let ordinary_after: Vec<u64> = journal.entries.iter().map(|entry| entry.seq).collect();
        assert_eq!(ordinary_after, ordinary_before);
        assert!(journal.get(1).is_none());
        assert!(
            journal
                .critical_entries
                .iter()
                .any(|critical| critical.entry.seq == 1)
        );
    }

    #[tokio::test]
    async fn restarted_remote_engine_accepts_a_replayed_question_response() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let session = SessionId::from_u128(78);
        let request = RequestId::new("restart-question-response");
        let event = EngineEvent::Agent {
            session,
            event: AgentEvent::QuestionRequest {
                id: request.clone(),
                title: "Pick".into(),
                questions: vec![hl_core::AgentQuestion {
                    header: "Strategy".into(),
                    question: "Which strategy?".into(),
                    options: Vec::new(),
                    multi_select: false,
                }],
            },
        };
        let critical_action = critical_journal_action(&event);
        let frame = Arc::new(encode_frame(&EngineServerFrame::Event { seq: 1, event }).unwrap());
        let mut journal = Journal::load(&path).unwrap();
        journal
            .push_with_flush(
                Arc::new(JournalEntry::new(1, frame)),
                false,
                false,
                critical_action,
            )
            .unwrap();
        drop(journal);

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine_inner(
            listener,
            "token".into(),
            NodeId::from_u128(83),
            "restart-requests".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
            RemoteServerExtras {
                journal_path: Some(path),
                ..RemoteServerExtras::default()
            },
        ));
        tokio::task::yield_now().await;
        let (mut client, _hello) =
            connect_and_hello(&endpoint, "token", "restart", "restart-client", None)
                .await
                .unwrap();
        assert!(matches!(
            next_server_event(&mut client).await,
            EngineEvent::Agent {
                event: AgentEvent::QuestionRequest { .. },
                ..
            }
        ));

        write_frame(
            &mut client,
            &EngineClientFrame::Command {
                id: 7,
                command: EngineCommand::RespondQuestion {
                    session,
                    request: request.clone(),
                    answers: vec![("Strategy".into(), "Linear".into())].into(),
                },
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), engine_inbox.recv()).await,
            Ok(Some(EngineCommand::RespondQuestion { .. }))
        ));
        assert!(matches!(
            next_server_event(&mut client).await,
            EngineEvent::Agent {
                event: AgentEvent::QuestionResolved { id, .. },
                ..
            } if id == request
        ));
        server.abort();
    }

    #[tokio::test]
    async fn request_lifecycle_events_flush_the_persistent_journal() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("events.journal");
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine_inner(
            listener,
            "token".into(),
            NodeId::from_u128(84),
            "journal-flush".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
            RemoteServerExtras {
                journal_path: Some(path.clone()),
                ..RemoteServerExtras::default()
            },
        ));
        tokio::task::yield_now().await;
        let (mut client, _hello) =
            connect_and_hello(&endpoint, "token", "flush", "flush-client", None)
                .await
                .unwrap();
        let session = SessionId::from_u128(84);
        let request = RequestId::new("flush-question");
        engine_outbox
            .send(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: request.clone(),
                    title: "Pick".into(),
                    questions: vec![hl_core::AgentQuestion {
                        header: "Strategy".into(),
                        question: "Which strategy?".into(),
                        options: Vec::new(),
                        multi_select: false,
                    }],
                },
            })
            .unwrap();
        let after_request = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let len = std::fs::metadata(&path)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
                if len > JOURNAL_MAGIC.len() as u64 {
                    break len;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("question request was not flushed to the journal");

        assert!(matches!(
            next_server_event(&mut client).await,
            EngineEvent::Agent {
                event: AgentEvent::QuestionRequest { .. },
                ..
            }
        ));
        write_frame(
            &mut client,
            &EngineClientFrame::Command {
                id: 7,
                command: EngineCommand::RespondQuestion {
                    session,
                    request,
                    answers: vec![("Strategy".into(), "Linear".into())].into(),
                },
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), engine_inbox.recv()).await,
            Ok(Some(EngineCommand::RespondQuestion { .. }))
        ));
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let len = std::fs::metadata(&path)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
                if len > after_request {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("question resolution was not flushed to the journal");
        assert!(matches!(
            next_server_event(&mut client).await,
            EngineEvent::Agent {
                event: AgentEvent::QuestionResolved { .. },
                ..
            }
        ));
        let after_resolution = std::fs::metadata(&path).unwrap().len();
        engine_outbox
            .send(EngineEvent::Agent {
                session,
                event: AgentEvent::TextDelta("bulk output".into()),
            })
            .unwrap();
        assert!(matches!(
            next_server_event(&mut client).await,
            EngineEvent::Agent {
                event: AgentEvent::TextDelta(_),
                ..
            }
        ));
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            after_resolution,
            "high-volume output bypassed the journal write batch"
        );
        server.abort();
        let journal = Journal::load(&path).unwrap();
        let replay = journal.replay(None);
        let journaled_event = |entry: &Arc<JournalEntry>| {
            decode_encoded_frame::<EngineServerFrame>(&entry.frame)
                .ok()
                .and_then(|frame| match frame {
                    EngineServerFrame::Event { event, .. } => Some(event),
                    _ => None,
                })
        };
        assert!(matches!(
            replay.first().and_then(journaled_event),
            Some(EngineEvent::Agent {
                event: AgentEvent::QuestionRequest { .. },
                ..
            })
        ));
        assert!(matches!(
            replay.get(1).and_then(journaled_event),
            Some(EngineEvent::Agent {
                event: AgentEvent::QuestionResolved { .. },
                ..
            })
        ));
        assert!(
            matches!(replay.len(), 2 | 3),
            "unexpected journaled event count: {}",
            replay.len()
        );
    }

    #[tokio::test]
    async fn reconnect_after_a_journal_reset_receives_the_full_snapshot() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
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
        engine_outbox
            .send(EngineEvent::Snapshot(Snapshot::default()))
            .unwrap();
        for _ in 0..50 {
            if let Ok(EngineServerFrame::HelloOk { latest_seq, .. }) =
                ping_remote(&endpoint, "token").await
                && latest_seq >= 1
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let mut stream = TcpStream::connect(endpoint.strip_prefix("tcp://").unwrap())
            .await
            .unwrap();
        write_frame(
            &mut stream,
            &EngineClientFrame::Hello {
                token: "token".into(),
                protocol: REMOTE_ENGINE_PROTOCOL,
                client: "test".into(),
                client_id: "reconnect-after-reset".into(),
                after_seq: Some(100),
                skip_replay: false,
                control_snapshot: false,
                include_sessions: false,
                probe_only: false,
                session_summary_version: None,
                session_summary_epoch: None,
            },
        )
        .await
        .unwrap();
        let _hello = read_frame(&mut stream).await.unwrap().unwrap();
        let payload = read_frame(&mut stream).await.unwrap().unwrap();
        let EngineServerFrame::Event { seq, event } =
            decode_frame::<EngineServerFrame>(&payload).unwrap()
        else {
            panic!("expected a replayed snapshot after a journal reset");
        };
        assert_eq!(seq, 1);
        assert!(matches!(event, EngineEvent::Snapshot(_)));
        server.abort();
    }

    #[tokio::test]
    async fn reconnect_after_journal_eviction_receives_a_synthesized_snapshot() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(12),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let project = hl_core::Project {
            id: ProjectId::from_u128(46),
            root: "/tmp/project".into(),
            name: "website".into(),
        };
        let session = hl_core::SessionMeta {
            id: SessionId::from_u128(47),
            account: AccountId::from_u128(48),
            project: project.id,
            title: "recovered shell".into(),
            cwd: "/tmp/project".into(),
            branch: None,
            updated_at: chrono::Utc::now(),
            archived: true,
            worktree: false,
            parent: None,
        };
        engine_outbox
            .send(EngineEvent::Snapshot(hl_core::Snapshot {
                accounts: Vec::new(),
                projects: vec![project.clone()],
                sessions: vec![session.clone()],
                usage: Vec::new(),
                capabilities: Vec::new(),
                turn_queues: Vec::new(),
                workspace: Some(project.id),
                configs: Vec::new(),
                archive_order: vec![session.id],
            }))
            .unwrap();
        engine_outbox
            .send(EngineEvent::SessionStatus {
                session: session.id,
                status: SessionStatus::Running,
            })
            .unwrap();
        let queue_entry = TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(49),
            kind: hl_core::TurnQueueKind::Prompt,
            text: "queued on another client".into(),
            attachment_count: 2,
            attachment_revision: 0,
        };
        engine_outbox
            .send(EngineEvent::TurnQueue {
                session: session.id,
                entries: vec![queue_entry.clone()],
            })
            .unwrap();
        for index in 0..4097 {
            engine_outbox
                .send(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Info,
                    text: format!("event {index}"),
                }))
                .unwrap();
        }
        for _ in 0..100 {
            if let Ok(EngineServerFrame::HelloOk { latest_seq, .. }) =
                ping_remote(&endpoint, "token").await
                && latest_seq >= 4099
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut stream = TcpStream::connect(endpoint.strip_prefix("tcp://").unwrap())
            .await
            .unwrap();
        write_frame(
            &mut stream,
            &EngineClientFrame::Hello {
                token: "token".into(),
                protocol: REMOTE_ENGINE_PROTOCOL,
                client: "test".into(),
                client_id: "reconnect-after-eviction".into(),
                after_seq: Some(1),
                skip_replay: false,
                control_snapshot: false,
                include_sessions: false,
                probe_only: false,
                session_summary_version: None,
                session_summary_epoch: None,
            },
        )
        .await
        .unwrap();
        let hello = read_frame(&mut stream).await.unwrap().unwrap();
        assert!(matches!(
            decode_frame::<EngineServerFrame>(&hello).unwrap(),
            EngineServerFrame::HelloOk { .. }
        ));
        let mut replay_events = std::collections::VecDeque::new();
        let (seq, event) = read_replay_server_event(&mut stream, &mut replay_events).await;
        assert_eq!(seq, 2);
        let EngineEvent::Snapshot(snapshot) = event else {
            panic!("expected a synthesized snapshot after journal eviction");
        };
        assert_eq!(snapshot.projects, vec![project]);
        assert_eq!(snapshot.sessions, vec![session.clone()]);
        assert_eq!(snapshot.turn_queues, vec![(session.id, vec![queue_entry])]);
        assert_eq!(snapshot.archive_order, vec![session.id]);
        let (seq, event) = read_replay_server_event(&mut stream, &mut replay_events).await;
        assert_eq!(seq, 3);
        assert!(matches!(
            event,
            EngineEvent::SessionStatus {
                status: SessionStatus::Running,
                ..
            }
        ));
        let (seq, _) = read_replay_server_event(&mut stream, &mut replay_events).await;
        assert_eq!(seq, 5);
        server.abort();
    }

    #[test]
    fn shared_entry_text_keeps_the_string_wire_encoding() {
        #[derive(serde::Serialize)]
        struct LegacyTurnQueueEntry {
            id: hl_core::TurnQueueId,
            kind: hl_core::TurnQueueKind,
            text: String,
            attachment_count: usize,
            attachment_revision: u32,
        }

        let id = hl_core::TurnQueueId::from_u128(9601);
        let legacy = bincode::serialize(&LegacyTurnQueueEntry {
            id,
            kind: hl_core::TurnQueueKind::Prompt,
            text: "shared text".into(),
            attachment_count: 0,
            attachment_revision: 0,
        })
        .unwrap();
        let shared = bincode::serialize(&TurnQueueEntry {
            id,
            kind: hl_core::TurnQueueKind::Prompt,
            text: "shared text".into(),
            attachment_count: 0,
            attachment_revision: 0,
        })
        .unwrap();
        assert_eq!(shared, legacy);
    }

    #[test]
    fn shared_image_bytes_keep_the_vec_wire_encoding() {
        #[derive(serde::Serialize)]
        enum LegacyAttachment {
            Image {
                mime: String,
                data: Vec<u8>,
            },
            #[allow(dead_code)]
            File(std::path::PathBuf),
        }

        let legacy = bincode::serialize(&LegacyAttachment::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3],
        })
        .unwrap();
        let shared = bincode::serialize(&hl_core::Attachment::Image {
            mime: "image/png".into(),
            data: vec![1, 2, 3].into(),
        })
        .unwrap();
        assert_eq!(shared, legacy);
    }

    #[test]
    fn settled_ids_stay_incremental_so_clients_receive_their_acknowledgement() {
        let session = SessionId::from_u128(96);
        let id = hl_core::TurnQueueId::from_u128(9601);
        let event = EngineEvent::TurnQueueChanges {
            session,
            changes: vec![TurnQueueChange::Settled { id }],
        };

        let compacted = compact_turn_queue_batch_with_state(&event, &[]);
        assert_eq!(compacted.len(), 1);
        assert!(matches!(compacted[0], EngineEvent::TurnQueueChanges { .. }));
    }

    #[test]
    fn small_turn_queue_change_batches_stay_incremental() {
        let session = SessionId::from_u128(97);
        let entry = TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(9701),
            kind: hl_core::TurnQueueKind::Prompt,
            text: "small change".into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let event = EngineEvent::TurnQueueChanges {
            session,
            changes: vec![TurnQueueChange::Enqueued {
                entry: entry.clone(),
            }],
        };
        let initial: Vec<_> = (0..8)
            .map(|index| TurnQueueEntry {
                id: hl_core::TurnQueueId::from_u128(100 + index),
                kind: hl_core::TurnQueueKind::Prompt,
                text: format!("existing queue entry {index}").into(),
                attachment_count: 0,
                attachment_revision: 0,
            })
            .collect();

        let compacted = compact_turn_queue_batch_with_state(&event, &initial);
        assert_eq!(compacted.len(), 1);
        assert!(matches!(compacted[0], EngineEvent::TurnQueueChanges { .. }));
    }

    #[test]
    fn compacted_batches_keep_settlement_ids_for_entries_that_never_became_visible() {
        let session = SessionId::from_u128(9850);
        let entry = |index: u128| {
            let mut seed = index.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let text = (0..192)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    char::from(b'!' + (seed % 90) as u8)
                })
                .collect::<String>();
            TurnQueueEntry {
                id: hl_core::TurnQueueId::from_u128(index),
                kind: hl_core::TurnQueueKind::Prompt,
                text: text.into(),
                attachment_count: 0,
                attachment_revision: 0,
            }
        };
        let transient = entry(9851);
        let changes = (0..48)
            .flat_map(|index| {
                let entry = entry(9851 + index);
                [
                    TurnQueueChange::Enqueued {
                        entry: entry.clone(),
                    },
                    TurnQueueChange::Removed { id: entry.id },
                ]
            })
            .collect();
        let event = EngineEvent::TurnQueueChanges { session, changes };

        let compacted = compact_turn_queue_batch_with_state(&event, &[]);
        assert_eq!(compacted.len(), 2);
        assert!(matches!(compacted[1], EngineEvent::TurnQueue { .. }));
        let EngineEvent::TurnQueueChanges { changes, .. } = &compacted[0] else {
            panic!("settlement removals were not preserved")
        };
        assert_eq!(changes.len(), 48);
        assert!(changes.iter().any(|change| matches!(
            change,
            TurnQueueChange::Settled { id } if *id == transient.id
        )));
    }

    #[test]
    fn compressible_large_turn_queue_change_batches_stay_incremental() {
        let session = SessionId::from_u128(98);
        let initial: Vec<_> = (0..2)
            .map(|index| TurnQueueEntry {
                id: hl_core::TurnQueueId::from_u128(index),
                kind: hl_core::TurnQueueKind::Prompt,
                text: format!("existing queue entry {index}").into(),
                attachment_count: 0,
                attachment_revision: 0,
            })
            .collect();
        let changes: Vec<_> = (0..256u128)
            .map(|index| {
                let mut seed = index.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                let text = (0..192)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        char::from(b'!' + (seed % 90) as u8)
                    })
                    .collect::<String>();
                TurnQueueChange::Enqueued {
                    entry: TurnQueueEntry {
                        id: hl_core::TurnQueueId::from_u128(9800 + index),
                        kind: hl_core::TurnQueueKind::Prompt,
                        text: text.into(),
                        attachment_count: 0,
                        attachment_revision: 0,
                    },
                }
            })
            .collect();
        let event = EngineEvent::TurnQueueChanges { session, changes };

        let compacted = compact_turn_queue_batch_with_state(&event, &initial);
        assert_eq!(compacted.len(), 1);
        assert!(
            matches!(compacted[0], EngineEvent::TurnQueueChanges { .. }),
            "compressible structural overhead should stay incremental"
        );
    }

    #[test]
    fn adjacent_turn_queue_changes_coalesce_in_order() {
        let session = SessionId::from_u128(94);
        let entry = |index: u128| TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(index),
            kind: hl_core::TurnQueueKind::Prompt,
            text: format!("entry {index}").into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let first_change = TurnQueueChange::Enqueued { entry: entry(1) };
        let second_change = TurnQueueChange::Enqueued { entry: entry(2) };
        let mut first = EngineEvent::TurnQueueChanges {
            session,
            changes: vec![first_change.clone()],
        };
        let next = EngineEvent::TurnQueueChanges {
            session,
            changes: vec![second_change.clone()],
        };

        assert!(coalesce_turn_queue_changes(&mut first, &next));
        let EngineEvent::TurnQueueChanges { changes, .. } = first else {
            unreachable!()
        };
        assert_eq!(changes, vec![first_change, second_change]);
    }

    #[test]
    fn incremental_replay_compacts_to_the_current_queue_state() {
        let session = SessionId::from_u128(95);
        let entry = |index: u128, text: &str| TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(index),
            kind: hl_core::TurnQueueKind::Prompt,
            text: text.into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let first = entry(1, "first");
        let second = entry(2, "second");
        let frame = |seq: u64, event: EngineEvent| {
            Arc::new(JournalEntry::with_replay_class(
                seq,
                Arc::new(
                    encode_frame(&EngineServerFrameRef::Event { seq, event: &event }).unwrap(),
                ),
                replay_class(&event),
            ))
        };
        let entries = vec![
            frame(
                1,
                EngineEvent::TurnQueueChanges {
                    session,
                    changes: vec![TurnQueueChange::Enqueued {
                        entry: first.clone(),
                    }],
                },
            ),
            frame(
                2,
                EngineEvent::TurnQueueChanges {
                    session,
                    changes: vec![TurnQueueChange::Enqueued {
                        entry: second.clone(),
                    }],
                },
            ),
            frame(
                3,
                EngineEvent::TurnQueueChanges {
                    session,
                    changes: vec![TurnQueueChange::Moved {
                        id: first.id,
                        position: 1,
                    }],
                },
            ),
        ];
        let current = HashMap::from([(session, vec![second.clone(), first.clone()])]);

        let compacted = compact_incremental_queue_replay(entries, &current).unwrap();
        assert_eq!(compacted.len(), 1);
        assert_eq!(compacted[0].seq, 3);
        let EngineServerFrame::Event { event, .. } =
            decode_encoded_frame(&compacted[0].frame).unwrap()
        else {
            unreachable!()
        };
        assert!(matches!(
            event,
            EngineEvent::TurnQueue { entries, .. }
                if entries == vec![second, first]
        ));
    }

    #[test]
    fn replay_compaction_replays_empty_state_for_entries_enqueued_before_the_window() {
        let session = SessionId::from_u128(9909);
        let removed = hl_core::TurnQueueId::from_u128(9910);
        let frame = Arc::new(JournalEntry::with_replay_class(
            7,
            Arc::new(
                encode_frame(&EngineServerFrameRef::Event {
                    seq: 7,
                    event: &EngineEvent::TurnQueueChanges {
                        session,
                        changes: vec![TurnQueueChange::Removed { id: removed }],
                    },
                })
                .unwrap(),
            ),
            ReplayClass::TurnQueueChanges(session),
        ));

        let compacted = compact_incremental_queue_replay(vec![frame], &HashMap::new()).unwrap();
        assert_eq!(compacted.len(), 1);
        assert_eq!(compacted[0].seq, 7);
        let EngineServerFrame::Event { event, .. } =
            decode_encoded_frame(&compacted[0].frame).unwrap()
        else {
            unreachable!()
        };
        assert!(matches!(
            event,
            EngineEvent::TurnQueue { entries, .. } if entries.is_empty()
        ));
    }

    #[test]
    fn replay_compaction_preserves_direct_dispatch_acknowledgements() {
        let session = SessionId::from_u128(9901);
        let direct = hl_core::TurnQueueId::from_u128(9902);
        let queued = TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(9903),
            kind: hl_core::TurnQueueKind::Prompt,
            text: "queued".into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let frame = |seq: u64, event: EngineEvent| {
            Arc::new(JournalEntry::with_replay_class(
                seq,
                Arc::new(
                    encode_frame(&EngineServerFrameRef::Event { seq, event: &event }).unwrap(),
                ),
                replay_class(&event),
            ))
        };
        let entries = vec![
            frame(
                1,
                EngineEvent::TurnQueueChanges {
                    session,
                    changes: vec![TurnQueueChange::Settled { id: direct }],
                },
            ),
            frame(
                2,
                EngineEvent::TurnQueueChanges {
                    session,
                    changes: vec![TurnQueueChange::Enqueued {
                        entry: queued.clone(),
                    }],
                },
            ),
        ];
        let current = HashMap::from([(session, vec![queued.clone()])]);

        let compacted = compact_incremental_queue_replay(entries, &current).unwrap();
        assert_eq!(compacted.len(), 2);
        let EngineServerFrame::Event { event, .. } =
            decode_encoded_frame(&compacted[0].frame).unwrap()
        else {
            unreachable!()
        };
        assert!(matches!(
            event,
            EngineEvent::TurnQueueChanges { changes, .. }
                if changes == vec![TurnQueueChange::Settled { id: direct }]
        ));
        let EngineServerFrame::Event { event, .. } =
            decode_encoded_frame(&compacted[1].frame).unwrap()
        else {
            unreachable!()
        };
        assert!(matches!(
            event,
            EngineEvent::TurnQueue { entries, .. } if entries == vec![queued]
        ));
    }

    #[test]
    fn replay_compaction_aggregates_duplicate_direct_dispatch_acknowledgements() {
        let session = SessionId::from_u128(9906);
        let first = hl_core::TurnQueueId::from_u128(9907);
        let second = hl_core::TurnQueueId::from_u128(9908);
        let frame = |seq: u64, id| {
            Arc::new(JournalEntry::with_replay_class(
                seq,
                Arc::new(
                    encode_frame(&EngineServerFrameRef::Event {
                        seq,
                        event: &EngineEvent::TurnQueueChanges {
                            session,
                            changes: vec![TurnQueueChange::Settled { id }],
                        },
                    })
                    .unwrap(),
                ),
                ReplayClass::TurnQueueChanges(session),
            ))
        };
        let entries = vec![frame(1, first), frame(2, second), frame(3, first)];

        let compacted = compact_incremental_queue_replay(entries, &HashMap::new()).unwrap();
        assert_eq!(compacted.len(), 1);
        assert_eq!(compacted[0].seq, 1);
        let EngineServerFrame::Event { event, .. } =
            decode_encoded_frame(&compacted[0].frame).unwrap()
        else {
            unreachable!()
        };
        assert!(matches!(
            event,
            EngineEvent::TurnQueueChanges { changes, .. }
                if changes
                    == vec![
                        TurnQueueChange::Settled { id: first },
                        TurnQueueChange::Settled { id: second },
                    ]
        ));
    }

    #[test]
    fn a_final_direct_dispatch_acknowledgement_is_not_replaced_by_full_state() {
        let session = SessionId::from_u128(9904);
        let direct = hl_core::TurnQueueId::from_u128(9905);
        let frame = Arc::new(JournalEntry::with_replay_class(
            1,
            Arc::new(
                encode_frame(&EngineServerFrameRef::Event {
                    seq: 1,
                    event: &EngineEvent::TurnQueueChanges {
                        session,
                        changes: vec![TurnQueueChange::Settled { id: direct }],
                    },
                })
                .unwrap(),
            ),
            ReplayClass::TurnQueueChanges(session),
        ));

        let compacted = compact_incremental_queue_replay(vec![frame], &HashMap::new()).unwrap();
        assert_eq!(compacted.len(), 1);
        let EngineServerFrame::Event { event, .. } =
            decode_encoded_frame(&compacted[0].frame).unwrap()
        else {
            unreachable!()
        };
        assert!(matches!(
            event,
            EngineEvent::TurnQueueChanges { changes, .. }
                if changes == vec![TurnQueueChange::Settled { id: direct }]
        ));
    }

    #[test]
    fn replay_compaction_keeps_cancellation_and_the_latest_queue_state() {
        let session = SessionId::from_u128(93);
        let entry = |index: u128, text: &str| TurnQueueEntry {
            id: hl_core::TurnQueueId::from_u128(index),
            kind: hl_core::TurnQueueKind::Prompt,
            text: text.into(),
            attachment_count: 0,
            attachment_revision: 0,
        };
        let frame = |seq: u64, event: EngineEvent| {
            Arc::new(JournalEntry::new(
                seq,
                Arc::new(
                    encode_frame(&EngineServerFrameRef::Event { seq, event: &event }).unwrap(),
                ),
            ))
        };
        let first = entry(1, "first");
        let second = entry(2, "second");
        let entries = vec![
            frame(
                1,
                EngineEvent::TurnQueue {
                    session,
                    entries: vec![first.clone()],
                },
            ),
            frame(
                2,
                EngineEvent::TurnQueue {
                    session,
                    entries: vec![first.clone(), second.clone()],
                },
            ),
            frame(
                3,
                EngineEvent::TurnQueueCancelled {
                    session,
                    entries: vec![first, second],
                },
            ),
            frame(
                4,
                EngineEvent::TurnQueue {
                    session,
                    entries: vec![entry(3, "replacement")],
                },
            ),
        ];

        let compacted = compact_replay(entries);
        let seqs: Vec<_> = compacted.iter().map(|entry| entry.seq).collect();
        assert_eq!(seqs, vec![3, 4]);
    }

    #[test]
    fn mux_proxy_discovers_the_local_mux_server_endpoint() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let daemon = data.join("daemon");
        let mux = data.join("mux");
        std::fs::create_dir_all(&mux).unwrap();
        std::fs::write(
            mux.join("server.json"),
            r#"{"endpoint":"tcp://127.0.0.1:39111","token":"mux-token"}"#,
        )
        .unwrap();
        let discovered = discover_mux_proxy_target(Some(&daemon));
        assert_eq!(discovered.endpoint, "127.0.0.1:39111");
        assert_eq!(discovered.token.as_deref(), Some("mux-token"));
        assert_eq!(
            discover_mux_proxy_target(None).endpoint,
            DEFAULT_MUX_PROXY_ADDRESS
        );
    }

    #[test]
    fn engine_and_mux_first_frames_are_distinguishable() {
        let hello = EngineClientFrame::Hello {
            token: "token".into(),
            protocol: REMOTE_ENGINE_PROTOCOL,
            client: "test".into(),
            client_id: "client".into(),
            after_seq: None,
            skip_replay: false,
            control_snapshot: false,
            include_sessions: false,
            probe_only: false,
            session_summary_version: None,
            session_summary_epoch: None,
        };
        let encoded = encode_frame(&hello).unwrap();
        assert_eq!(encoded[4], 0);
        assert_ne!(encoded[4], MUX_FRAME_HELLO);
    }

    #[tokio::test]
    async fn unified_endpoint_proxies_mux_connections() {
        let mux_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let mux_endpoint = mux_listener.local_addr().unwrap().to_string();
        let mux = tokio::spawn(async move {
            let (mut stream, _) = mux_listener.accept().await.unwrap();
            let mut length = [0_u8; 4];
            stream.read_exact(&mut length).await.unwrap();
            let length = u32::from_le_bytes(length) as usize;
            let mut payload = vec![0_u8; length];
            stream.read_exact(&mut payload).await.unwrap();
            assert_eq!(payload[0], MUX_FRAME_HELLO);
            assert!(payload.windows(9).any(|window| window == b"mux-token"));
            assert!(!payload.windows(12).any(|window| window == b"daemon-token"));
            stream.write_all(b"pong").await.unwrap();
        });

        let temp = tempfile::tempdir().unwrap();
        let mux_root = temp.path().join("mux");
        std::fs::create_dir_all(&mux_root).unwrap();
        std::fs::create_dir_all(temp.path().join("daemon")).unwrap();
        std::fs::write(
            mux_root.join("server.json"),
            format!(r#"{{"endpoint":"tcp://{mux_endpoint}","token":"mux-token"}}"#),
        )
        .unwrap();

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine_inner(
            listener,
            "daemon-token".into(),
            NodeId::from_u128(15),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
            RemoteServerExtras {
                journal_path: Some(temp.path().join("daemon").join("events.journal")),
                mux_proxy: MuxProxyMode::Auto,
                ..RemoteServerExtras::default()
            },
        ));
        tokio::task::yield_now().await;

        let mut client = TcpStream::connect(endpoint).await.unwrap();
        let hello = br#"{"token":"daemon-token","protocol":1,"client":"test"}"#;
        client
            .write_all(&(hello.len() as u32 + 1).to_le_bytes())
            .await
            .unwrap();
        client.write_u8(MUX_FRAME_HELLO).await.unwrap();
        client.write_all(hello).await.unwrap();
        let mut response = [0_u8; 4];
        client.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"pong");

        mux.await.unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn unified_endpoint_accepts_compressed_engine_hello() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = listener.local_addr().unwrap();
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(16),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;

        let hello = EngineClientFrame::Hello {
            token: "token".into(),
            protocol: REMOTE_ENGINE_PROTOCOL,
            client: "x".repeat(4096),
            client_id: "client".into(),
            after_seq: None,
            skip_replay: false,
            control_snapshot: false,
            include_sessions: false,
            probe_only: false,
            session_summary_version: None,
            session_summary_epoch: None,
        };
        let encoded = encode_frame(&hello).unwrap();
        assert_ne!(
            u32::from_le_bytes(encoded[..4].try_into().unwrap()) & FRAME_FLAGS,
            0
        );
        let mut client = TcpStream::connect(endpoint).await.unwrap();
        client.write_all(&encoded).await.unwrap();
        let response = read_frame(&mut client).await.unwrap().unwrap();
        let response: EngineServerFrame = decode_frame(&response).unwrap();
        assert!(matches!(response, EngineServerFrame::HelloOk { .. }));
        server.abort();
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
            .push_with_flush(
                Arc::new(JournalEntry::new(41, frame)),
                false,
                false,
                CriticalJournalAction::TrackBase,
            )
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
            RemoteServerExtras {
                journal_path: Some(path),
                ..RemoteServerExtras::default()
            },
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

    #[test]
    fn normalized_load_average_rejects_invalid_samples() {
        assert_eq!(normalized_load_average(2.0, 4), Some(0.5));
        assert_eq!(normalized_load_average(8.0, 4), Some(1.0));
        assert_eq!(normalized_load_average(-1.0, 4), None);
        assert_eq!(normalized_load_average(f64::NAN, 4), None);
        assert_eq!(normalized_load_average(1.0, 0), None);
    }

    #[test]
    fn memory_sample_clamps_platform_counters() {
        assert_eq!(memory_sample(100, 25), Some((25, 0.75)));
        assert_eq!(memory_sample(100, 125), Some((125, 0.0)));
        assert_eq!(memory_sample(0, 25), None);
    }

    #[test]
    fn repository_labels_include_namespaced_remote_identities() {
        let labels = repository_labels_from_remote_url(
            "https://token@example.com/hyperlattice/hyperlattice.git",
        );
        assert!(labels.contains("hyperlattice/hyperlattice"));
        assert!(labels.contains("hyperlattice"));
        assert!(!labels.iter().any(|label| label.contains("token")));

        let labels =
            repository_labels_from_remote_url("git@example.com:group/subgroup/project.git");
        assert!(labels.contains("group/subgroup/project"));
        assert!(labels.contains("subgroup/project"));
        assert!(labels.contains("project"));
    }

    #[test]
    fn repository_labels_do_not_expose_local_paths() {
        let labels = repository_labels_from_remote_url("/home/builder/private/project.git");
        assert_eq!(labels.iter().collect::<Vec<_>>(), ["project"]);
        let labels = repository_labels_from_remote_url("C:\\Users\\builder\\private\\project.git");
        assert_eq!(labels.iter().collect::<Vec<_>>(), ["project"]);
    }

    #[test]
    fn repository_labels_use_effective_git_configuration() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(
            std::process::Command::new("git")
                .arg("init")
                .arg(root)
                .output()
                .unwrap()
                .status
                .success()
        );
        let git_dir = root.join(".git");
        let mut config = std::fs::OpenOptions::new()
            .append(true)
            .open(git_dir.join("config"))
            .unwrap();
        use std::io::Write;
        writeln!(
            config,
            r#"
[extensions]
    worktreeConfig = true
[remote "upstream"] # fetch
    url = https://example.org/team/alpha.git
[remote "mirror"] url = https://example.org/team/mirror.git"#
        )
        .unwrap();
        drop(config);
        std::fs::write(
            git_dir.join("config.worktree"),
            r#"[remote "local"]
    url = https://example.org/team/local.git
"#,
        )
        .unwrap();
        #[cfg(unix)]
        {
            let real = root.join("git-data");
            std::fs::rename(&git_dir, &real).unwrap();
            std::os::unix::fs::symlink(real, git_dir).unwrap();
        }
        let labels = project_repository_labels(&Project {
            id: ProjectId::from_u128(99),
            root: root.to_path_buf(),
            name: "checkout".into(),
        });
        for name in ["team/alpha", "team/mirror", "team/local"] {
            assert!(labels.contains(name), "{labels:?}");
        }
    }

    #[test]
    fn project_repository_labels_include_git_remotes() {
        let temp = tempfile::tempdir().unwrap();
        let init = std::process::Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .arg("init")
            .output()
            .unwrap();
        assert!(init.status.success());
        let remote = std::process::Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args([
                "remote",
                "add",
                "origin",
                "git@example.com:hyperlattice/hyperlattice.git",
            ])
            .output()
            .unwrap();
        assert!(remote.status.success());
        let push = std::process::Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args([
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://example.org/fork/beta.git",
            ])
            .output()
            .unwrap();
        assert!(push.status.success());
        let labels = project_repository_labels(&Project {
            id: ProjectId::from_u128(99),
            root: temp.path().to_path_buf(),
            name: "worktree-random".into(),
        });
        assert!(labels.contains("worktree-random"));
        assert!(labels.contains("hyperlattice/hyperlattice"));
        assert!(labels.contains("hyperlattice"));
        assert!(labels.contains("fork/beta"));
        assert!(labels.contains("beta"));
    }

    #[test]
    fn session_summaries_are_bounded_to_the_newest_unarchived_sessions() {
        let hub = test_hub();
        let project = ProjectId::from_u128(993);
        let account = AccountId::from_u128(994);
        let started = chrono::Utc::now();
        for index in 0..70_u128 {
            let id = SessionId::from_u128(20_000 + index);
            hub.sessions.write().unwrap().insert(id);
            hub.session_meta.write().unwrap().insert(
                id,
                SessionMeta {
                    id,
                    account,
                    project,
                    title: format!("session {index}"),
                    cwd: PathBuf::from("/tmp/probe-bench"),
                    branch: None,
                    updated_at: started + chrono::Duration::seconds(index as i64),
                    archived: index == 69,
                    worktree: false,
                    parent: None,
                },
            );
        }

        let summaries = hub.session_summaries();
        assert_eq!(summaries.len(), 64);
        assert_eq!(summaries[0].title, "session 68");
        assert_eq!(summaries[63].title, "session 5");
        assert!(
            !summaries
                .iter()
                .any(|session| session.title == "session 69")
        );
        assert!(
            summaries
                .windows(2)
                .all(|pair| pair[0].updated_at >= pair[1].updated_at)
        );
    }

    #[tokio::test]
    async fn hello_reports_node_capabilities_and_load() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine_inner(
            listener,
            "token".into(),
            NodeId::from_u128(41),
            "tagged-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
            RemoteServerExtras {
                node_tags: vec!["heavy".into()],
                max_concurrency: Some(3),
                ..RemoteServerExtras::default()
            },
        ));
        tokio::task::yield_now().await;
        let hello = ping_remote(&endpoint, "token").await.unwrap();
        let EngineServerFrame::HelloOk {
            capabilities, load, ..
        } = hello
        else {
            panic!("expected hello ok");
        };
        assert_eq!(capabilities.tags, vec!["heavy"]);
        assert_eq!(capabilities.os, std::env::consts::OS);
        assert_eq!(capabilities.max_concurrency, 3);
        assert_eq!(load.active_turns, 0);
        server.abort();
    }

    #[tokio::test]
    async fn hello_reports_recent_session_summaries() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(42),
            "session-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let project = hl_core::Project {
            id: ProjectId::from_u128(43),
            root: "/tmp/project".into(),
            name: "website".into(),
        };
        let session = hl_core::SessionMeta {
            id: SessionId::from_u128(44),
            account: AccountId::from_u128(45),
            project: project.id,
            title: "distributed shell".into(),
            cwd: "/tmp/project".into(),
            branch: None,
            updated_at: chrono::Utc::now(),
            archived: false,
            worktree: false,
            parent: None,
        };
        engine_outbox
            .send(EngineEvent::Snapshot(hl_core::Snapshot {
                accounts: vec![Account {
                    id: AccountId::from_u128(45),
                    provider: ProviderId::Claude,
                    label: "personal".into(),
                    identity: None,
                    profile: hl_core::Profile::Isolated("/tmp/profile".into()),
                    login: Vec::new(),
                    removable: false,
                }],
                projects: vec![project],
                sessions: vec![session.clone()],
                usage: Vec::new(),
                capabilities: Vec::new(),
                turn_queues: Vec::new(),
                workspace: None,
                configs: Vec::new(),
                archive_order: Vec::new(),
            }))
            .unwrap();
        engine_outbox
            .send(EngineEvent::SessionStatus {
                session: session.id,
                status: SessionStatus::Running,
            })
            .unwrap();

        let mut summaries = Vec::new();
        for _ in 0..20 {
            if let Ok(EngineServerFrame::HelloOk { sessions, .. }) =
                ping_remote(&endpoint, "token").await
            {
                summaries = sessions;
                if summaries.len() == 1 && summaries[0].status == SessionStatus::Running {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].title, "distributed shell");
        assert_eq!(summaries[0].project_name, "website");
        assert_eq!(summaries[0].status, SessionStatus::Running);

        let EngineServerFrame::HelloOk {
            sessions: light_sessions,
            load,
            ..
        } = probe_remote_capacity(&endpoint, "token").await.unwrap()
        else {
            panic!("expected hello ok");
        };
        assert!(light_sessions.is_empty());
        assert_eq!(load.sessions, 1);
        server.abort();
    }

    #[tokio::test]
    async fn peer_probes_refetch_session_summaries_only_when_they_change() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(91),
            "watched-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        let project = ProjectId::from_u128(9101);
        let session = SessionId::from_u128(9102);
        engine_outbox
            .send(EngineEvent::Snapshot(hl_core::Snapshot {
                projects: vec![hl_core::Project {
                    id: project,
                    root: "/tmp/watched".into(),
                    name: "watched".into(),
                }],
                sessions: vec![SessionMeta {
                    id: session,
                    account: AccountId::from_u128(9103),
                    project,
                    title: "watched chat".into(),
                    cwd: "/tmp/watched".into(),
                    branch: None,
                    updated_at: chrono::Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                }],
                ..hl_core::Snapshot::default()
            }))
            .unwrap();

        let mut first = None;
        for _ in 0..20 {
            if let Ok(frame @ EngineServerFrame::HelloOk { .. }) =
                probe_remote_peer(&endpoint, "token", None, None).await
            {
                let EngineServerFrame::HelloOk {
                    sessions,
                    epoch,
                    session_summary_version,
                    ..
                } = frame
                else {
                    unreachable!();
                };
                if sessions.len() == 1 {
                    first = Some((session_summary_version, epoch.unwrap()));
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let (version, epoch) = first.expect("initial peer probe did not include the session");

        let EngineServerFrame::HelloOk {
            sessions: cached_sessions,
            load: cached_load,
            session_summary_version: cached_version,
            ..
        } = probe_remote_peer(&endpoint, "token", Some(version), Some(epoch))
            .await
            .unwrap()
        else {
            panic!("expected hello ok");
        };
        assert!(cached_sessions.is_empty());
        assert_eq!(cached_version, version);
        assert_eq!(cached_load.sessions, 1);

        let EngineServerFrame::HelloOk {
            sessions: restarted_sessions,
            ..
        } = probe_remote_peer(
            &endpoint,
            "token",
            Some(version),
            Some(epoch.wrapping_add(1)),
        )
        .await
        .unwrap()
        else {
            panic!("expected hello ok");
        };
        assert_eq!(restarted_sessions.len(), 1);

        engine_outbox
            .send(EngineEvent::SessionStatus {
                session,
                status: SessionStatus::Running,
            })
            .unwrap();
        let mut refreshed = Vec::new();
        for _ in 0..20 {
            let EngineServerFrame::HelloOk { sessions, .. } =
                probe_remote_peer(&endpoint, "token", Some(version), Some(epoch))
                    .await
                    .unwrap()
            else {
                panic!("expected hello ok");
            };
            if sessions.len() == 1 {
                refreshed = sessions;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].status, SessionStatus::Running);
        server.abort();
    }

    #[tokio::test]
    async fn skip_replay_handshake_skips_journal_replay() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(80),
            "snapshot-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        engine_outbox
            .send(EngineEvent::Snapshot(hl_core::Snapshot::default()))
            .unwrap();
        for index in 0..32 {
            engine_outbox
                .send(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Info,
                    text: format!("old event {index}"),
                }))
                .unwrap();
        }
        let mut replicated = 0;
        for _ in 0..100 {
            if let Ok(EngineServerFrame::HelloOk { latest_seq, .. }) =
                ping_remote(&endpoint, "token").await
            {
                replicated = latest_seq;
                if latest_seq >= 33 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(replicated, 33);
        let EngineServerFrame::HelloOk {
            snapshot: ping_snapshot,
            ..
        } = ping_remote(&endpoint, "token").await.unwrap()
        else {
            panic!("expected hello ok");
        };
        assert!(ping_snapshot.is_none());
        let (mut stream, hello) = connect_and_hello_inner(
            &endpoint,
            "token",
            "snapshot-test",
            "snapshot-test-client",
            HelloOptions {
                skip_replay: true,
                control_snapshot: true,
                ..HelloOptions::default()
            },
        )
        .await
        .unwrap();
        let EngineServerFrame::HelloOk { snapshot, .. } = hello else {
            panic!("expected hello ok");
        };
        assert!(snapshot.is_some());
        let replay =
            tokio::time::timeout(Duration::from_millis(150), read_frame(&mut stream)).await;
        assert!(
            replay.is_err(),
            "snapshot-only handshake replayed journal events: {replay:?}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn handoff_transfers_transcript_and_native_checkpoint_to_a_peer() {
        let target_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let target_endpoint = format!("tcp://{}", target_listener.local_addr().unwrap());
        let (target_commands, mut target_inbox) = mpsc::unbounded_channel();
        let (target_outbox, target_events) = mpsc::unbounded_channel();
        let target = tokio::spawn(serve_remote_engine(
            target_listener,
            "target-token".into(),
            NodeId::from_u128(60),
            "mars".into(),
            EngineHandle {
                commands: target_commands,
                events: target_events,
            },
        ));
        let target_account = Account {
            id: AccountId::from_u128(61),
            provider: ProviderId::Claude,
            label: "personal".into(),
            identity: None,
            profile: hl_core::Profile::Isolated("/tmp/target-profile".into()),
            login: Vec::new(),
            removable: false,
        };
        let target_project = Project {
            id: ProjectId::from_u128(62),
            root: "/remote/work/website".into(),
            name: "website".into(),
        };
        target_outbox
            .send(EngineEvent::Snapshot(hl_core::Snapshot {
                accounts: vec![target_account.clone()],
                projects: vec![target_project.clone()],
                sessions: Vec::new(),
                usage: vec![(target_account.id, UsageState::Fresh(Vec::new()))],
                capabilities: Vec::new(),
                turn_queues: Vec::new(),
                workspace: None,
                configs: Vec::new(),
                archive_order: Vec::new(),
            }))
            .unwrap();
        let (imported_sender, mut imported) = mpsc::unbounded_channel();
        let target_events_outbox = target_outbox.clone();
        let target_account_id = target_account.id;
        let target_project_id = target_project.id;
        let target_actor = tokio::spawn(async move {
            while let Some(command) = target_inbox.recv().await {
                let EngineCommand::ImportSession {
                    account,
                    project,
                    title,
                    cwd,
                    events,
                    native_id,
                    resume_context,
                } = command
                else {
                    continue;
                };
                let session = SessionMeta {
                    id: SessionId::from_u128(63),
                    account,
                    project,
                    title: title.clone(),
                    cwd: cwd.clone(),
                    branch: None,
                    updated_at: chrono::Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                };
                target_events_outbox
                    .send(EngineEvent::SessionUpserted(session))
                    .unwrap();
                imported_sender
                    .send((
                        account,
                        project,
                        title,
                        cwd,
                        events,
                        native_id,
                        resume_context,
                    ))
                    .unwrap();
                assert_eq!(account, target_account_id);
                assert_eq!(project, target_project_id);
            }
        });

        let source_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let source_endpoint = format!("tcp://{}", source_listener.local_addr().unwrap());
        let (source_commands, mut source_inbox) = mpsc::unbounded_channel();
        let (source_outbox, source_events) = mpsc::unbounded_channel();
        let source = tokio::spawn(serve_remote_engine_inner(
            source_listener,
            "source-token".into(),
            NodeId::from_u128(70),
            "earth".into(),
            EngineHandle {
                commands: source_commands,
                events: source_events,
            },
            RemoteServerExtras {
                peers: vec![DaemonPeer {
                    name: "mars".into(),
                    endpoint: target_endpoint.clone(),
                    token: "target-token".into(),
                }],
                ..RemoteServerExtras::default()
            },
        ));
        let source_account = Account {
            id: AccountId::from_u128(71),
            provider: ProviderId::Claude,
            label: "personal".into(),
            identity: None,
            profile: hl_core::Profile::Isolated("/tmp/source-profile".into()),
            login: Vec::new(),
            removable: false,
        };
        let source_project = Project {
            id: ProjectId::from_u128(72),
            root: "/local/work/website".into(),
            name: "website".into(),
        };
        let session = SessionMeta {
            id: SessionId::from_u128(73),
            account: source_account.id,
            project: source_project.id,
            title: "distributed migration".into(),
            cwd: "/local/work/website/crates/app".into(),
            branch: None,
            updated_at: chrono::Utc::now(),
            archived: false,
            worktree: false,
            parent: None,
        };
        source_outbox
            .send(EngineEvent::Snapshot(hl_core::Snapshot {
                accounts: vec![source_account],
                projects: vec![source_project],
                sessions: vec![session.clone()],
                usage: Vec::new(),
                capabilities: Vec::new(),
                turn_queues: Vec::new(),
                workspace: None,
                configs: Vec::new(),
                archive_order: Vec::new(),
            }))
            .unwrap();
        source_outbox
            .send(EngineEvent::SessionBound {
                session: session.id,
                native_id: "native-thread-1".into(),
                resume_session: SessionId::from_u128(74),
            })
            .unwrap();
        source_outbox
            .send(EngineEvent::SessionStatus {
                session: session.id,
                status: SessionStatus::Running,
            })
            .unwrap();
        let history_events = vec![
            AgentEvent::UserMessage("continue this on mars".into()),
            AgentEvent::TextItemStarted,
            AgentEvent::TextDelta("working".into()),
            AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
        ];
        let history_for_engine = history_events.clone();
        let source_events_outbox = source_outbox.clone();
        let (archived_sender, mut archived) = mpsc::unbounded_channel();
        let source_actor = tokio::spawn(async move {
            while let Some(command) = source_inbox.recv().await {
                match command {
                    EngineCommand::LoadHistoryComplete { session } => {
                        source_events_outbox
                            .send(EngineEvent::History {
                                session,
                                events: history_for_engine.clone(),
                                complete: true,
                                base_seq: 0,
                                next_seq: 0,
                                cursor_hash: 0,
                                reset: true,
                                speculative_tail: false,
                                has_more: false,
                            })
                            .unwrap();
                    }
                    EngineCommand::ArchiveSession { session } => {
                        archived_sender.send(session).unwrap();
                    }
                    _ => {}
                }
            }
        });
        for _ in 0..100 {
            if let Ok(EngineServerFrame::HelloOk { latest_seq, .. }) =
                ping_remote(&source_endpoint, "source-token").await
                && latest_seq >= 2
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let mut client = connect_remote(RemoteClientOptions {
            endpoint: source_endpoint,
            token: "source-token".into(),
            client: "test".into(),
        });
        client
            .commands
            .send(EngineCommand::HandoffSession {
                session: session.id,
                node: "mars".into(),
            })
            .unwrap();
        let queued = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = client.events.recv().await {
                if matches!(
                    &event,
                    EngineEvent::Notice(notice)
                        if notice.level == NoticeLevel::Info
                            && notice.text.contains("Queued handoff")
                ) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap();
        assert!(queued);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), imported.recv())
                .await
                .is_err(),
            "handoff ran before the active turn finished"
        );
        source_outbox
            .send(EngineEvent::SessionStatus {
                session: session.id,
                status: SessionStatus::Idle,
            })
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(5), imported.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(received.0, target_account.id);
        assert_eq!(received.1, target_project.id);
        assert_eq!(received.2, "distributed migration");
        assert_eq!(received.3, PathBuf::from("/remote/work/website/crates/app"));
        assert_eq!(received.4, history_events);
        assert_eq!(received.5.as_deref(), Some("native-thread-1"));
        assert!(received.6);
        let archived_session = tokio::time::timeout(Duration::from_secs(5), archived.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(archived_session, session.id);
        let saw_success = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = client.events.recv().await {
                if matches!(
                    &event,
                    EngineEvent::Notice(notice)
                        if notice.level == NoticeLevel::Success
                            && notice.text.contains("provider-native resume")
                ) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap();
        assert!(saw_success);
        source_actor.abort();
        target_actor.abort();
        source.abort();
        target.abort();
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
            RemoteServerExtras {
                journal_path: Some(root.join("events.journal")),
                ..RemoteServerExtras::default()
            },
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
        let statuses = read_daemon_peer_status(&root);
        assert_eq!(statuses.len(), 1);
        assert!(statuses[0].connected);
        assert_eq!(statuses[0].node, Some(NodeId::from_u128(30)));
        assert_eq!(statuses[0].node_name.as_deref(), Some("mars"));
        assert!(statuses[0].capabilities.is_some());
        assert!(statuses[0].load.is_some());
        earth.abort();
        mars.abort();
    }

    #[tokio::test]
    #[ignore = "manual network performance benchmark"]
    async fn benchmark_network_throughput() {
        use std::time::Instant;

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(50),
            "benchmark-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let mut client = connect_remote(RemoteClientOptions {
            endpoint,
            token: "token".into(),
            client: "benchmark".into(),
        });
        const COUNT: usize = 4096;
        let event = |index: usize| EngineEvent::Agent {
            session: hl_core::SessionId::from_u128(51 + index as u128),
            event: hl_core::AgentEvent::TextDelta("benchmark delta".into()),
        };

        let events_start = Instant::now();
        for index in 0..COUNT {
            engine_outbox.send(event(index)).unwrap();
        }
        let mut received = 0;
        let events_result = tokio::time::timeout(Duration::from_secs(10), async {
            while received < COUNT {
                match client.events.recv().await {
                    Some(EngineEvent::Agent { .. }) => received += 1,
                    Some(_) => {}
                    None => break,
                }
            }
            received
        })
        .await;
        let event_elapsed = events_start.elapsed();
        let received_events = events_result.unwrap_or(0);

        let consumer = tokio::spawn(async move {
            let mut received = 0;
            while received < COUNT {
                if engine_inbox.recv().await.is_some() {
                    received += 1;
                } else {
                    break;
                }
            }
            received
        });
        let commands_start = Instant::now();
        for _ in 0..COUNT {
            client
                .commands
                .send(EngineCommand::SearchHistory {
                    query: "benchmark".into(),
                    limit: 1,
                })
                .unwrap();
        }
        let received_commands = tokio::time::timeout(Duration::from_secs(10), consumer)
            .await
            .map(|joined| joined.unwrap_or(0))
            .unwrap_or(0);
        let command_elapsed = commands_start.elapsed();

        let delta_session = hl_core::SessionId::from_u128(20_000);
        let coalesced_start = Instant::now();
        for _ in 0..COUNT {
            engine_outbox
                .send(EngineEvent::Agent {
                    session: delta_session,
                    event: hl_core::AgentEvent::TextDelta("x".into()),
                })
                .unwrap();
        }
        let mut coalesced_output_events = 0_usize;
        let mut coalesced_chars = 0_usize;
        let _ = tokio::time::timeout(Duration::from_secs(10), async {
            while coalesced_chars < COUNT {
                match client.events.recv().await {
                    Some(EngineEvent::Agent {
                        session,
                        event: hl_core::AgentEvent::TextDelta(text),
                    }) if session == delta_session => {
                        coalesced_output_events += 1;
                        coalesced_chars += text.len();
                    }
                    Some(_) => {}
                    None => break,
                }
            }
        })
        .await;
        let coalesced_elapsed = coalesced_start.elapsed();

        let report = serde_json::json!({
            "events_requested": COUNT,
            "events_received": received_events,
            "event_elapsed_ms": event_elapsed.as_secs_f64() * 1000.0,
            "events_per_second": received_events as f64 / event_elapsed.as_secs_f64().max(0.000001),
            "commands_requested": COUNT,
            "commands_received": received_commands,
            "command_elapsed_ms": command_elapsed.as_secs_f64() * 1000.0,
            "commands_per_second": received_commands as f64 / command_elapsed.as_secs_f64().max(0.000001),
            "coalesced_input_deltas": COUNT,
            "coalesced_output_events": coalesced_output_events,
            "coalesced_output_chars": coalesced_chars,
            "coalesced_event_reduction": COUNT as f64 / coalesced_output_events.max(1) as f64,
            "coalesced_elapsed_ms": coalesced_elapsed.as_secs_f64() * 1000.0,
            "coalesced_deltas_per_second": coalesced_chars as f64 / coalesced_elapsed.as_secs_f64().max(0.000001),
        });
        let path = std::env::temp_dir().join("hyperlattice-remote-network-benchmark.json");
        std::fs::write(&path, serde_json::to_string_pretty(&report).unwrap()).unwrap();
        println!(
            "remote network benchmark written to {}\n{}",
            path.display(),
            serde_json::to_string_pretty(&report).unwrap()
        );
        server.abort();
    }

    #[tokio::test]
    #[ignore = "requires a reachable SSH test host in HL_TEST_SSH_TARGET"]
    async fn ssh_transport_connects_remote_engine() {
        let Ok(target) = std::env::var("HL_TEST_SSH_TARGET") else {
            return;
        };
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "ssh-token".into(),
            NodeId::from_u128(40),
            "ssh-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;
        let endpoint = format!("ssh://{target}/127.0.0.1:{port}");
        let (_stream, hello) = connect_and_hello(&endpoint, "ssh-token", "test", "ssh-test", None)
            .await
            .unwrap();
        assert!(matches!(
            hello,
            EngineServerFrame::HelloOk {
                node,
                ..
            } if node == NodeId::from_u128(40)
        ));
        server.abort();
    }

    #[tokio::test]
    async fn client_resyncs_from_scratch_when_the_daemon_epoch_changes() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for epoch in [1_u64, 2, 2] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let payload = read_frame(&mut stream).await.unwrap().unwrap();
                let hello: EngineClientFrame = decode_frame(&payload).unwrap();
                let EngineClientFrame::Hello { after_seq, .. } = hello else {
                    panic!("client did not hello");
                };
                seen.push(after_seq);
                write_frame(
                    &mut stream,
                    &EngineServerFrame::HelloOk {
                        protocol: REMOTE_ENGINE_PROTOCOL,
                        node: NodeId::from_u128(15),
                        node_name: "test-node".into(),
                        latest_seq: 5,
                        capabilities: NodeCapabilities::default(),
                        load: NodeLoad::default(),
                        sessions: Vec::new(),
                        snapshot: None,
                        epoch: Some(epoch),
                        session_summary_version: 0,
                    },
                )
                .await
                .unwrap();
                if epoch == 1 {
                    write_frame(
                        &mut stream,
                        &EngineServerFrame::Event {
                            seq: 5,
                            event: EngineEvent::SessionStatus {
                                session: hl_core::SessionId::from_u128(1),
                                status: SessionStatus::Idle,
                            },
                        },
                    )
                    .await
                    .unwrap();
                }
            }
            seen
        });
        let _client = connect_remote(RemoteClientOptions {
            endpoint,
            token: "unused-by-this-server".into(),
            client: "test".into(),
        });
        let seen = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(seen, vec![None, Some(5), None]);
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
                        capabilities: NodeCapabilities::default(),
                        load: NodeLoad::default(),
                        sessions: Vec::new(),
                        snapshot: None,
                        epoch: None,
                        session_summary_version: 0,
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
    async fn send_remote_command_waits_for_the_daemon_acknowledgement() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(81),
            "commands".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        send_remote_command(
            &endpoint,
            "token",
            EngineCommand::AddProject {
                root: PathBuf::from("/tmp/hyperlattice-command-test"),
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            engine_inbox.recv().await,
            Some(EngineCommand::AddProject { root })
                if root == Path::new("/tmp/hyperlattice-command-test")
        ));
        server.abort();
    }

    #[tokio::test]
    async fn send_remote_command_can_wait_for_a_matching_result_notice() {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, mut engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(14),
            "test-node".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::spawn(async move {
            assert!(matches!(
                engine_inbox.recv().await,
                Some(EngineCommand::AddProject { .. })
            ));
            engine_outbox
                .send(EngineEvent::Notice(Notice {
                    level: NoticeLevel::Success,
                    text: "handoff-result".into(),
                }))
                .unwrap();
        });
        let result = send_remote_command_and_wait(
            &endpoint,
            "token",
            EngineCommand::AddProject {
                root: PathBuf::from("/tmp/hyperlattice-command-test"),
            },
            Some("handoff-result"),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            RemoteCommandResult::Notice {
                level: NoticeLevel::Success,
                ..
            }
        ));
        server.abort();
    }

    #[test]
    fn request_resolver_validates_shape_before_accepting() {
        let session = hl_core::SessionId::from_u128(77);
        let permission = RequestId::new("resolver-permission");
        let mut resolver = RequestResolver::default();
        resolver.track_event(&EngineEvent::Agent {
            session,
            event: AgentEvent::PermissionRequest {
                id: permission.clone(),
                tool_call: None,
                title: "Run".into(),
                detail: None,
                options: vec![hl_core::PermissionOption {
                    id: "allow-once".into(),
                    label: "Allow once".into(),
                    kind: hl_core::PermissionKind::AllowOnce,
                }],
            },
        });
        assert!(!resolver.accept_permission_response(session, &permission, "allow-always"));
        assert_eq!(resolver.pending_len(), 1);
        assert!(resolver.accept_permission_response(session, &permission, "allow-once"));
        assert!(!resolver.accept_permission_response(session, &permission, "allow-once"));

        let question = RequestId::new("resolver-question");
        resolver.track_event(&EngineEvent::Agent {
            session,
            event: AgentEvent::QuestionRequest {
                id: question.clone(),
                title: "Choose".into(),
                questions: vec![
                    hl_core::AgentQuestion {
                        header: "First".into(),
                        question: "First?".into(),
                        options: Vec::new(),
                        multi_select: false,
                    },
                    hl_core::AgentQuestion {
                        header: "Second".into(),
                        question: "Second?".into(),
                        options: Vec::new(),
                        multi_select: false,
                    },
                ],
            },
        });
        assert!(!resolver.accept_question_response(
            session,
            &question,
            &[("First".into(), "one".into())]
        ));
        assert!(!resolver.accept_question_response(
            session,
            &question,
            &[
                ("First".into(), "one".into()),
                ("First".into(), "duplicate".into())
            ]
        ));
        assert!(!resolver.accept_question_response(
            session,
            &question,
            &[
                ("First".into(), "one".into()),
                ("Second".into(), "   ".into())
            ]
        ));
        assert!(resolver.accept_question_response(
            session,
            &question,
            &[
                ("First".into(), "one".into()),
                ("Second".into(), "two".into())
            ]
        ));
    }

    #[test]
    fn only_arbitration_lifecycle_events_flush_the_journal_immediately() {
        let session = SessionId::from_u128(90);
        let request = RequestId::new("flush-classification");
        for event in [
            EngineEvent::SessionRemoved(session),
            EngineEvent::SessionReverted { session, turn: 0 },
            EngineEvent::SessionCleared { session },
            EngineEvent::Agent {
                session,
                event: AgentEvent::PermissionResolved {
                    id: request.clone(),
                    option: "allow-once".into(),
                },
            },
            EngineEvent::Agent {
                session,
                event: AgentEvent::TurnEnded(hl_core::StopReason::EndTurn),
            },
        ] {
            assert!(requires_immediate_journal_flush(&event));
        }
        assert!(!requires_immediate_journal_flush(&EngineEvent::Agent {
            session,
            event: AgentEvent::TextDelta("output".into()),
        }));
    }

    #[test]
    fn request_resolver_broadcasts_a_resolution_only_once() {
        let session = hl_core::SessionId::from_u128(80);
        let request = RequestId::new("resolver-first-win");
        let mut resolver = RequestResolver::default();
        assert!(resolver.track_event(&EngineEvent::Agent {
            session,
            event: AgentEvent::PermissionRequest {
                id: request.clone(),
                tool_call: None,
                title: "Run".into(),
                detail: None,
                options: vec![hl_core::PermissionOption {
                    id: "allow-once".into(),
                    label: "Allow once".into(),
                    kind: hl_core::PermissionKind::AllowOnce,
                }],
            },
        }));
        assert!(resolver.accept_permission_response(session, &request, "allow-once"));
        let resolution = EngineEvent::Agent {
            session,
            event: AgentEvent::PermissionResolved {
                id: request,
                option: "allow-once".into(),
            },
        };
        assert!(resolver.track_event(&resolution));
        assert!(!resolver.track_event(&resolution));
        assert!(!resolver.track_event(&resolution));
    }

    #[test]
    fn request_resolver_evicts_resolved_entries_before_pending_requests() {
        let session = hl_core::SessionId::from_u128(81);
        let mut resolver = RequestResolver::default();
        let resolved = RequestId::new("resolver-eviction-resolved");
        assert!(resolver.track_event(&EngineEvent::Agent {
            session,
            event: AgentEvent::PermissionResolved {
                id: resolved,
                option: "allow-once".into(),
            },
        }));
        for index in 0..MAX_PENDING_REQUESTS {
            resolver.track_event(&EngineEvent::Agent {
                session,
                event: AgentEvent::PermissionRequest {
                    id: RequestId::new(format!("resolver-eviction-{index}")),
                    tool_call: None,
                    title: "Run".into(),
                    detail: None,
                    options: vec![hl_core::PermissionOption {
                        id: "allow-once".into(),
                        label: "Allow once".into(),
                        kind: hl_core::PermissionKind::AllowOnce,
                    }],
                },
            });
        }
        assert_eq!(resolver.pending_len(), MAX_PENDING_REQUESTS);
    }

    #[test]
    fn request_resolver_drops_prompts_when_session_history_is_invalidated() {
        let session = hl_core::SessionId::from_u128(79);
        for terminal in [
            EngineEvent::SessionCleared { session },
            EngineEvent::SessionReverted { session, turn: 0 },
            EngineEvent::SessionRemoved(session),
        ] {
            let request = RequestId::new("invalidated-permission");
            let mut resolver = RequestResolver::default();
            resolver.track_event(&EngineEvent::Agent {
                session,
                event: AgentEvent::PermissionRequest {
                    id: request.clone(),
                    tool_call: None,
                    title: "Run".into(),
                    detail: None,
                    options: vec![hl_core::PermissionOption {
                        id: "allow-once".into(),
                        label: "Allow once".into(),
                        kind: hl_core::PermissionKind::AllowOnce,
                    }],
                },
            });
            assert_eq!(resolver.pending_len(), 1);
            resolver.track_event(&terminal);
            assert_eq!(resolver.pending_len(), 0);
            assert!(!resolver.accept_permission_response(session, &request, "allow-once"));
        }
    }

    #[test]
    fn request_resolver_ignores_unanswerable_requests() {
        let session = hl_core::SessionId::from_u128(78);
        let mut resolver = RequestResolver::default();
        resolver.track_event(&EngineEvent::Agent {
            session,
            event: AgentEvent::PermissionRequest {
                id: RequestId::new("empty-permission"),
                tool_call: None,
                title: "Run".into(),
                detail: None,
                options: Vec::new(),
            },
        });
        resolver.track_event(&EngineEvent::Agent {
            session,
            event: AgentEvent::QuestionRequest {
                id: RequestId::new("empty-question"),
                title: "Choose".into(),
                questions: Vec::new(),
            },
        });
        assert_eq!(resolver.pending_len(), 0);
    }

    async fn next_server_event(stream: &mut Transport) -> EngineEvent {
        loop {
            let payload = tokio::time::timeout(Duration::from_secs(2), read_frame(stream))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match decode_frame::<EngineServerFrame>(&payload).unwrap() {
                EngineServerFrame::Event { event, .. } => return event,
                EngineServerFrame::Events { mut events } => {
                    return events.remove(0).1;
                }
                EngineServerFrame::Ping
                | EngineServerFrame::CommandAck { .. }
                | EngineServerFrame::HelloOk { .. } => {}
                EngineServerFrame::Error { message } => panic!("remote engine error: {message}"),
            }
        }
    }

    async fn wait_command_ack(stream: &mut Transport, wanted: u64) {
        loop {
            let payload = tokio::time::timeout(Duration::from_secs(2), read_frame(stream))
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match decode_frame::<EngineServerFrame>(&payload).unwrap() {
                EngineServerFrame::CommandAck { id } if id == wanted => return,
                EngineServerFrame::Ping
                | EngineServerFrame::CommandAck { .. }
                | EngineServerFrame::Event { .. }
                | EngineServerFrame::Events { .. }
                | EngineServerFrame::HelloOk { .. } => {}
                EngineServerFrame::Error { message } => panic!("remote engine error: {message}"),
            }
        }
    }

    async fn remote_request_test_server() -> (
        String,
        tokio::task::JoinHandle<Result<()>>,
        mpsc::UnboundedSender<EngineEvent>,
        mpsc::UnboundedReceiver<EngineCommand>,
    ) {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, engine_inbox) = mpsc::unbounded_channel();
        let (engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(82),
            "requests".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        (endpoint, server, engine_outbox, engine_inbox)
    }

    #[tokio::test]
    async fn concurrent_permission_responses_are_atomic_and_broadcast_the_winner() {
        let (endpoint, server, engine_outbox, mut engine_inbox) =
            remote_request_test_server().await;
        let session = hl_core::SessionId::from_u128(201);
        let request = RequestId::new("permission-race");
        let options = vec![
            hl_core::PermissionOption {
                id: "allow-once".into(),
                label: "Allow once".into(),
                kind: hl_core::PermissionKind::AllowOnce,
            },
            hl_core::PermissionOption {
                id: "reject-once".into(),
                label: "Reject".into(),
                kind: hl_core::PermissionKind::RejectOnce,
            },
        ];
        let (mut first, _hello) =
            connect_and_hello(&endpoint, "token", "first", "first-client", None)
                .await
                .unwrap();
        let (mut second, _hello) =
            connect_and_hello(&endpoint, "token", "second", "second-client", None)
                .await
                .unwrap();
        engine_outbox
            .send(EngineEvent::Agent {
                session,
                event: AgentEvent::PermissionRequest {
                    id: request.clone(),
                    tool_call: None,
                    title: "Run tests".into(),
                    detail: None,
                    options,
                },
            })
            .unwrap();
        assert!(matches!(
            next_server_event(&mut first).await,
            EngineEvent::Agent {
                event: AgentEvent::PermissionRequest { .. },
                ..
            }
        ));
        assert!(matches!(
            next_server_event(&mut second).await,
            EngineEvent::Agent {
                event: AgentEvent::PermissionRequest { .. },
                ..
            }
        ));

        write_frame(
            &mut first,
            &EngineClientFrame::Command {
                id: 1,
                command: EngineCommand::RespondPermission {
                    session,
                    request: request.clone(),
                    option: "reject-once".into(),
                },
            },
        )
        .await
        .unwrap();
        write_frame(
            &mut second,
            &EngineClientFrame::Command {
                id: 1,
                command: EngineCommand::RespondPermission {
                    session,
                    request: request.clone(),
                    option: "allow-once".into(),
                },
            },
        )
        .await
        .unwrap();

        let forwarded = tokio::time::timeout(Duration::from_secs(2), engine_inbox.recv())
            .await
            .unwrap()
            .unwrap();
        let EngineCommand::RespondPermission {
            option: winning_option,
            ..
        } = forwarded
        else {
            panic!("forwarded command was not a permission response");
        };
        assert!(matches!(
            winning_option.as_str(),
            "reject-once" | "allow-once"
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(150), engine_inbox.recv())
                .await
                .is_err()
        );
        for stream in [&mut first, &mut second] {
            assert!(matches!(
                next_server_event(stream).await,
                EngineEvent::Agent {
                    event: AgentEvent::PermissionResolved { id, option },
                    ..
                } if id == request && option == winning_option
            ));
        }
        server.abort();
    }

    #[tokio::test]
    async fn concurrent_question_responses_are_atomic_validated_and_broadcast() {
        let (endpoint, server, engine_outbox, mut engine_inbox) =
            remote_request_test_server().await;
        let session = hl_core::SessionId::from_u128(202);
        let request = RequestId::new("question-race");
        let questions = vec![hl_core::AgentQuestion {
            header: "Strategy".into(),
            question: "Which backoff?".into(),
            options: vec![hl_core::QuestionOption {
                label: "Exponential".into(),
                description: "Doubles each wait".into(),
            }],
            multi_select: false,
        }];
        let (mut first, _hello) =
            connect_and_hello(&endpoint, "token", "first", "question-first", None)
                .await
                .unwrap();
        let (mut second, _hello) =
            connect_and_hello(&endpoint, "token", "second", "question-second", None)
                .await
                .unwrap();
        engine_outbox
            .send(EngineEvent::Agent {
                session,
                event: AgentEvent::QuestionRequest {
                    id: request.clone(),
                    title: "Pick strategy".into(),
                    questions,
                },
            })
            .unwrap();
        let _ = next_server_event(&mut first).await;
        let _ = next_server_event(&mut second).await;

        write_frame(
            &mut first,
            &EngineClientFrame::Command {
                id: 1,
                command: EngineCommand::RespondQuestion {
                    session,
                    request: request.clone(),
                    answers: vec![("Wrong header".into(), "invalid".into())].into(),
                },
            },
        )
        .await
        .unwrap();
        wait_command_ack(&mut first, 1).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), engine_inbox.recv())
                .await
                .is_err()
        );
        write_frame(
            &mut second,
            &EngineClientFrame::Command {
                id: 1,
                command: EngineCommand::RespondQuestion {
                    session,
                    request: request.clone(),
                    answers: vec![("Strategy".into(), "Exponential".into())].into(),
                },
            },
        )
        .await
        .unwrap();
        write_frame(
            &mut first,
            &EngineClientFrame::Command {
                id: 2,
                command: EngineCommand::RespondQuestion {
                    session,
                    request: request.clone(),
                    answers: vec![("Strategy".into(), "Linear".into())].into(),
                },
            },
        )
        .await
        .unwrap();

        let forwarded = tokio::time::timeout(Duration::from_secs(2), engine_inbox.recv())
            .await
            .unwrap()
            .unwrap();
        let EngineCommand::RespondQuestion {
            answers: winning_answers,
            ..
        } = forwarded
        else {
            panic!("forwarded command was not a question response");
        };
        assert!(
            winning_answers.len() == 1
                && (winning_answers[0] == ("Strategy".to_owned(), "Exponential".to_owned())
                    || winning_answers[0] == ("Strategy".to_owned(), "Linear".to_owned()))
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(150), engine_inbox.recv())
                .await
                .is_err()
        );
        for stream in [&mut first, &mut second] {
            assert!(matches!(
                next_server_event(stream).await,
                EngineEvent::Agent {
                    event: AgentEvent::QuestionResolved { id, answers },
                    ..
                } if id == request && answers == winning_answers
            ));
        }
        server.abort();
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
    fn server_frame_bincode_variant_indexes_remain_append_only() {
        fn variant_index(frame: &EngineServerFrame) -> u32 {
            let bytes = bincode::serialize(frame).unwrap();
            u32::from_le_bytes(bytes[..4].try_into().unwrap())
        }

        assert_eq!(variant_index(&EngineServerFrame::CommandAck { id: 1 }), 4);
        assert_eq!(
            variant_index(&EngineServerFrame::Events { events: vec![] }),
            5
        );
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
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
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

    #[tokio::test]
    #[ignore = "manual performance benchmark"]
    async fn benchmark_capacity_probe_roundtrip() {
        use std::time::Instant;

        fn median_us(mut samples: Vec<u128>) -> f64 {
            samples.sort_unstable();
            samples[samples.len() / 2] as f64
        }

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let endpoint = format!("tcp://{}", listener.local_addr().unwrap());
        let (server_commands, _engine_inbox) = mpsc::unbounded_channel();
        let (_engine_outbox, engine_events) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_remote_engine(
            listener,
            "token".into(),
            NodeId::from_u128(992),
            "probe-bench".into(),
            EngineHandle {
                commands: server_commands,
                events: engine_events,
            },
        ));
        tokio::task::yield_now().await;

        let persistent_full_probe = || {
            connect_and_hello_inner(
                &endpoint,
                "token",
                "hyperlattice-cli",
                "hyperlattice-cli",
                HelloOptions {
                    skip_replay: true,
                    include_sessions: true,
                    ..HelloOptions::default()
                },
            )
        };
        for _ in 0..10 {
            std::hint::black_box(persistent_full_probe().await.unwrap());
            std::hint::black_box(probe_remote_capacity(&endpoint, "token").await.unwrap());
        }
        let iterations = 200;
        let mut full = Vec::with_capacity(iterations);
        for _ in 0..iterations {
            let started = Instant::now();
            std::hint::black_box(persistent_full_probe().await.unwrap());
            full.push(started.elapsed().as_micros());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut capacity = Vec::with_capacity(iterations);
        for _ in 0..iterations {
            let started = Instant::now();
            std::hint::black_box(probe_remote_capacity(&endpoint, "token").await.unwrap());
            capacity.push(started.elapsed().as_micros());
        }
        server.abort();

        let full_us = median_us(full);
        let capacity_us = median_us(capacity);
        println!(
            "capacity probe roundtrip benchmark: {}",
            serde_json::to_string_pretty(&serde_json::json!({
                "iterations": iterations,
                "persistent_probe_median_us": full_us,
                "capacity_probe_median_us": capacity_us,
                "roundtrip_speedup": full_us / capacity_us.max(1.0),
            }))
            .unwrap()
        );
    }

    #[test]
    #[ignore = "manual performance benchmark"]
    fn benchmark_placement_probe_payload() {
        use std::time::Instant;

        let hub = test_hub();
        let project = Project {
            id: ProjectId::from_u128(990),
            root: PathBuf::from("/tmp/probe-bench"),
            name: "probe-bench".into(),
        };
        hub.projects
            .write()
            .unwrap()
            .insert(project.id, project.clone());
        fn legacy_session_summaries(hub: &Hub) -> Vec<NodeSessionSummary> {
            let metas = hub.session_meta.read().unwrap().clone();
            let statuses = hub.session_status.read().unwrap().clone();
            let projects = hub.projects.read().unwrap().clone();
            let mut sessions: Vec<_> = metas
                .values()
                .filter(|session| !session.archived)
                .map(|session| NodeSessionSummary {
                    session: session.id,
                    project: session.project,
                    project_name: projects
                        .get(&session.project)
                        .map(|project| project.name.clone())
                        .unwrap_or_else(|| "unknown".into()),
                    title: session.title.clone(),
                    status: statuses
                        .get(&session.id)
                        .copied()
                        .unwrap_or(SessionStatus::Idle),
                    updated_at: session.updated_at,
                })
                .collect();
            sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_at));
            sessions.truncate(64);
            sessions
        }

        fn measure_summary_generation(
            iterations: usize,
            mut operation: impl FnMut() -> Vec<NodeSessionSummary>,
        ) -> (f64, f64, f64) {
            for _ in 0..10 {
                std::hint::black_box(operation());
            }
            let before = GLOBAL.stats();
            let started = Instant::now();
            for _ in 0..iterations {
                std::hint::black_box(operation());
            }
            let elapsed = started.elapsed().as_micros() as f64 / iterations as f64;
            let after = GLOBAL.stats();
            (
                elapsed,
                (after.bytes_allocated - before.bytes_allocated) as f64 / iterations as f64,
                (after.allocations - before.allocations) as f64 / iterations as f64,
            )
        }

        let mut reports = Vec::new();
        for session_count in [0_usize, 8, 64, 256] {
            hub.session_meta.write().unwrap().clear();
            hub.sessions.write().unwrap().clear();
            for index in 0..session_count {
                let session = SessionMeta {
                    id: SessionId::from_u128(10_000 + index as u128),
                    account: AccountId::from_u128(991),
                    project: project.id,
                    title: format!(
                        "Investigate distributed scheduler regression {index:03}-{:016x}",
                        (index as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                    ),
                    cwd: project.root.clone(),
                    branch: Some("main".into()),
                    updated_at: chrono::Utc::now(),
                    archived: false,
                    worktree: false,
                    parent: None,
                };
                hub.sessions.write().unwrap().insert(session.id);
                hub.session_meta
                    .write()
                    .unwrap()
                    .insert(session.id, session);
            }

            let iterations = 200;
            let (legacy_us, legacy_allocated_bytes, legacy_allocations) =
                measure_summary_generation(iterations, || legacy_session_summaries(&hub));
            let (summaries_us, allocated_bytes, allocations) =
                measure_summary_generation(iterations, || hub.session_summaries());
            let summaries = hub.session_summaries();
            let frame = |sessions: Vec<NodeSessionSummary>| EngineServerFrame::HelloOk {
                protocol: REMOTE_ENGINE_PROTOCOL,
                node: hub.node,
                node_name: hub.node_name.clone(),
                latest_seq: 0,
                capabilities: hub.capabilities.read().unwrap().clone(),
                load: hub.load(),
                sessions,
                snapshot: None,
                epoch: Some(hub.epoch),
                session_summary_version: 0,
            };
            let full_frame = frame(summaries);
            let light_frame = frame(Vec::new());
            let full_raw_bytes = bincode::serialize(&full_frame).unwrap().len() + 4;
            let light_raw_bytes = bincode::serialize(&light_frame).unwrap().len() + 4;
            let full_wire_bytes = encode_frame(&full_frame).unwrap().len();
            let light_wire_bytes = encode_frame(&light_frame).unwrap().len();
            reports.push(serde_json::json!({
                "daemon_sessions": session_count,
                "summarized_sessions": session_count.min(64),
                "legacy_summary_generation_us": legacy_us,
                "summary_generation_us": summaries_us,
                "summary_generation_speedup": legacy_us / summaries_us.max(0.001),
                "legacy_summary_allocated_bytes": legacy_allocated_bytes,
                "summary_allocated_bytes": allocated_bytes,
                "summary_allocation_reduction": legacy_allocated_bytes / allocated_bytes.max(1.0),
                "legacy_summary_allocation_count": legacy_allocations,
                "summary_allocation_count": allocations,
                "full_probe_raw_bytes": full_raw_bytes,
                "capacity_probe_raw_bytes": light_raw_bytes,
                "raw_byte_reduction": full_raw_bytes as f64 / light_raw_bytes.max(1) as f64,
                "full_probe_wire_bytes": full_wire_bytes,
                "capacity_probe_wire_bytes": light_wire_bytes,
                "wire_byte_reduction": full_wire_bytes as f64 / light_wire_bytes.max(1) as f64,
            }));
        }
        println!(
            "placement probe benchmark: {}",
            serde_json::to_string_pretty(&reports).unwrap()
        );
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
                .push(
                    Arc::new(JournalEntry::with_replay_class(
                        seq,
                        frame,
                        ReplayClass::Other,
                    )),
                    false,
                )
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
        let persistent_frames: Vec<_> = (1..=4096)
            .map(|seq| {
                Arc::new(encode_frame(&EngineServerFrameRef::Event { seq, event: &event }).unwrap())
            })
            .collect();
        let persistent_start = Instant::now();
        for (index, frame) in persistent_frames.iter().enumerate() {
            persistent
                .push(
                    Arc::new(JournalEntry::with_replay_class(
                        index as u64 + 1,
                        Arc::clone(frame),
                        ReplayClass::Other,
                    )),
                    false,
                )
                .unwrap();
        }
        let persistent_append_elapsed = persistent_start.elapsed();
        drop(persistent);
        let persistent_stats_before = GLOBAL.stats();
        let persistent_load_start = Instant::now();
        let reloaded = Journal::load(&temp.path().join("events.journal")).unwrap();
        let persistent_load_elapsed = persistent_load_start.elapsed();
        let persistent_stats_after = GLOBAL.stats();
        let persistent_load_allocated_bytes =
            persistent_stats_after.bytes_allocated - persistent_stats_before.bytes_allocated;
        let reloaded_entries = reloaded.entries.len();
        drop(reloaded);

        let legacy_path = temp.path().join("events-v3.journal");
        let mut legacy_bytes = Vec::with_capacity(
            8 + persistent_frames
                .iter()
                .map(|frame| frame.len() + JOURNAL_RECORD_HEADER_BYTES)
                .sum::<usize>(),
        );
        legacy_bytes.extend_from_slice(JOURNAL_MAGIC_V3);
        for (index, frame) in persistent_frames.iter().enumerate() {
            legacy_bytes.extend_from_slice(&(index as u64 + 1).to_le_bytes());
            legacy_bytes.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            legacy_bytes.extend_from_slice(&[JOURNAL_RECORD_ORDINARY, 0, 0, 0]);
            legacy_bytes.extend_from_slice(frame);
        }
        std::fs::write(&legacy_path, legacy_bytes).unwrap();
        let legacy_stats_before = GLOBAL.stats();
        let legacy_load_start = Instant::now();
        let legacy_reloaded = Journal::load(&legacy_path).unwrap();
        let legacy_load_elapsed = legacy_load_start.elapsed();
        let legacy_stats_after = GLOBAL.stats();
        let legacy_load_allocated_bytes =
            legacy_stats_after.bytes_allocated - legacy_stats_before.bytes_allocated;
        let legacy_entries = legacy_reloaded.entries.len();
        drop(legacy_reloaded);

        let mut arbitration = Journal::default();
        let snapshot = EngineEvent::Snapshot(Snapshot::default());
        arbitration
            .push_with_flush(
                journal_test_frame(1, snapshot.clone()),
                true,
                false,
                critical_journal_action(&snapshot),
            )
            .unwrap();
        let question = journal_test_question(hl_core::SessionId::from_u128(7), "bench-question");
        arbitration
            .push_with_flush(
                journal_test_frame(2, question.clone()),
                false,
                false,
                critical_journal_action(&question),
            )
            .unwrap();
        let compressed_frame = Arc::new(compressed.clone());
        for seq in 3..=4098 {
            arbitration
                .push(
                    Arc::new(JournalEntry::with_replay_class(
                        seq,
                        Arc::clone(&compressed_frame),
                        ReplayClass::Other,
                    )),
                    false,
                )
                .unwrap();
        }
        let arbitration_full_start = Instant::now();
        let arbitration_full: Vec<_> = arbitration.retained_entries();
        let arbitration_full_elapsed = arbitration_full_start.elapsed();
        let arbitration_critical_bytes = arbitration.critical_bytes;
        let arbitration_base_bytes = arbitration
            .base_entry
            .as_ref()
            .map_or(0, |entry| entry.frame.len());
        let arbitration_retained_request = arbitration_full.iter().any(|entry| entry.seq == 2);
        let resolver_scan_start = Instant::now();
        let recovered_resolver = replay_request_resolver(&arbitration);
        let resolver_scan_elapsed = resolver_scan_start.elapsed();
        let recovery_scan_start = Instant::now();
        let recovery_frames = replay_open_request_frames(&arbitration);
        let recovery_scan_elapsed = recovery_scan_start.elapsed();

        let mut critical = Journal::load(&temp.path().join("critical-events.journal")).unwrap();
        let critical_start = Instant::now();
        for (index, frame) in persistent_frames.iter().enumerate() {
            critical
                .push_with_flush(
                    Arc::new(JournalEntry::with_replay_class(
                        index as u64 + 1,
                        Arc::clone(frame),
                        ReplayClass::Other,
                    )),
                    false,
                    true,
                    CriticalJournalAction::None,
                )
                .unwrap();
        }
        let critical_append_elapsed = critical_start.elapsed();
        drop(critical);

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
            "persistent_load_ms": persistent_load_elapsed.as_secs_f64() * 1000.0,
            "persistent_load_entries": reloaded_entries,
            "persistent_load_allocated_bytes": persistent_load_allocated_bytes,
            "legacy_persistent_load_ms": legacy_load_elapsed.as_secs_f64() * 1000.0,
            "legacy_persistent_load_entries": legacy_entries,
            "legacy_persistent_load_allocated_bytes": legacy_load_allocated_bytes,
            "persistent_load_speedup": legacy_load_elapsed.as_secs_f64() / persistent_load_elapsed.as_secs_f64().max(0.000001),
            "persistent_load_allocation_reduction": legacy_load_allocated_bytes as f64 / persistent_load_allocated_bytes.max(1) as f64,
            "arbitration_retained_events": arbitration_full.len(),
            "arbitration_retained_scan_us": arbitration_full_elapsed.as_micros(),
            "arbitration_retained_request_after_eviction": arbitration_retained_request,
            "arbitration_recovery_frames": recovery_frames.len(),
            "arbitration_recovery_scan_us": recovery_scan_elapsed.as_micros(),
            "arbitration_resolver_scan_us": resolver_scan_elapsed.as_micros(),
            "arbitration_resolver_pending": recovered_resolver.pending_len(),
            "arbitration_critical_bytes": arbitration_critical_bytes,
            "arbitration_base_bytes": arbitration_base_bytes,
            "critical_flush_append_4096_ms": critical_append_elapsed.as_secs_f64() * 1000.0,
            "critical_flush_appends_per_second": 4096.0 / critical_append_elapsed.as_secs_f64().max(0.000001),
            "critical_flush_cost_ratio": critical_append_elapsed.as_secs_f64() / persistent_append_elapsed.as_secs_f64().max(0.000001),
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
            base_seq: 0,
            next_seq: 0,
            cursor_hash: 0,
            reset: true,
            speculative_tail: false,
            has_more: false,
        };
        EVENTS.fetch_add(1, Ordering::Relaxed);
        let binary = bincode::serialize(&event).unwrap();
        let json = serde_json::to_vec(&event).unwrap();
        assert!(binary.len() < json.len());
    }

    #[test]
    fn shared_question_resolution_types_keep_their_wire_shapes() {
        let answers_vec = vec![("Strategy".to_owned(), "Linear".to_owned())];
        let answers: hl_core::QuestionAnswers = answers_vec.clone().into();
        assert_eq!(
            bincode::serialize(&answers_vec).unwrap(),
            bincode::serialize(&answers).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&answers_vec).unwrap(),
            serde_json::to_vec(&answers).unwrap()
        );

        let request_text = "question-1".to_owned();
        let request = RequestId::new("question-1");
        assert_eq!(
            bincode::serialize(&request_text).unwrap(),
            bincode::serialize(&request.0).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&request_text).unwrap(),
            serde_json::to_vec(&request.0).unwrap()
        );

        let frame = EngineServerFrame::Event {
            seq: 1,
            event: EngineEvent::Agent {
                session: SessionId::from_u128(1),
                event: AgentEvent::QuestionResolved {
                    id: request,
                    answers,
                },
            },
        };
        let decoded: EngineServerFrame =
            decode_encoded_frame(&encode_frame(&frame).unwrap()).unwrap();
        assert!(matches!(
            decoded,
            EngineServerFrame::Event {
                event: EngineEvent::Agent {
                    event: AgentEvent::QuestionResolved { .. },
                    ..
                },
                ..
            }
        ));
    }
}

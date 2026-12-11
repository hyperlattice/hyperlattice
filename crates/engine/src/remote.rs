use crate::EngineHandle;
use crate::live::{self, LiveOptions};
use eyre::{Context as _, Result, bail, eyre};
use hl_core::{EngineCommand, EngineEvent, NodeId, Notice, NoticeLevel};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::VecDeque;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, broadcast, mpsc};
use uuid::Uuid;

pub const REMOTE_ENGINE_PROTOCOL: u16 = 1;
pub const MAX_REMOTE_FRAME: usize = 96 * 1024 * 1024;
pub const DEFAULT_REMOTE_ENGINE_PORT: u16 = 7412;
const FRAME_COMPRESSED_LZ4: u32 = 1 << 31;
const FRAME_COMPRESSED_ZSTD: u32 = 1 << 30;
const FRAME_FLAGS: u32 = FRAME_COMPRESSED_LZ4 | FRAME_COMPRESSED_ZSTD;
const COMPRESSION_THRESHOLD: usize = 256;
const ZSTD_COMPRESSION_THRESHOLD: usize = 4096;
const JOURNAL_EVENT_LIMIT: usize = 4096;
const JOURNAL_BYTE_LIMIT: usize = 32 * 1024 * 1024;
const CLIENT_QUEUE: usize = 1024;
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
        after_seq: Option<u64>,
    },
    Command(EngineCommand),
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

async fn write_encoded_frame<W>(writer: &mut W, bytes: &[u8]) -> Result<()>
where
    W: AsyncWrite + Unpin,
{
    writer.write_all(bytes).await?;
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

#[derive(Default)]
struct Journal {
    entries: VecDeque<Arc<JournalEntry>>,
    bytes: usize,
}

impl Journal {
    fn push(&mut self, entry: Arc<JournalEntry>, replaces_state: bool) {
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
    broadcast: broadcast::Sender<Arc<JournalEntry>>,
    commands: mpsc::UnboundedSender<EngineCommand>,
    shutdown: Notify,
}

impl Hub {
    fn append_event(&self, seq: u64, event: &EngineEvent) -> Result<()> {
        let frame = Arc::new(encode_frame(&EngineServerFrameRef::Event { seq, event })?);
        let entry = Arc::new(JournalEntry { seq, frame });
        self.journal.write().unwrap().push(
            Arc::clone(&entry),
            matches!(event, EngineEvent::Snapshot(_)),
        );
        let _ = self.broadcast.send(entry);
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
    let (broadcast, _) = broadcast::channel(CLIENT_QUEUE);
    let hub = Arc::new(Hub {
        token,
        node,
        node_name,
        next_seq: AtomicU64::new(1),
        journal: RwLock::new(Journal::default()),
        broadcast,
        commands: engine.commands.clone(),
        shutdown: Notify::new(),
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
    Ok(())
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
    let write_hub = Arc::clone(&hub);
    tokio::spawn(async move {
        if let Err(error) = write_client(writer, write_hub, latest_seq, replay, subscription).await
        {
            eprintln!("remote engine writer error: {error}");
        }
    });

    loop {
        let Some(payload) = read_frame(&mut reader).await? else {
            return Ok(());
        };
        match decode_frame::<EngineClientFrame>(&payload)? {
            EngineClientFrame::Command(command) => {
                if matches!(command, EngineCommand::Shutdown) {
                    continue;
                }
                if hub.commands.send(command).is_err() {
                    return Ok(());
                }
            }
            EngineClientFrame::Stop => {
                hub.shutdown.notify_one();
                return Ok(());
            }
            EngineClientFrame::Hello { .. } => {}
        }
    }
}

async fn write_client(
    mut writer: OwnedWriteHalf,
    hub: Arc<Hub>,
    latest_seq: u64,
    replay: Vec<Arc<JournalEntry>>,
    mut subscription: broadcast::Receiver<Arc<JournalEntry>>,
) -> Result<()> {
    write_frame(
        &mut writer,
        &EngineServerFrame::HelloOk {
            protocol: REMOTE_ENGINE_PROTOCOL,
            node: hub.node,
            node_name: hub.node_name.clone(),
            latest_seq,
        },
    )
    .await?;
    let mut written = 0;
    for entry in replay {
        written = written.max(entry.seq);
        write_encoded_frame(&mut writer, &entry.frame).await?;
    }
    let mut heartbeat = tokio::time::interval(HEARTBEAT_INTERVAL);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                write_frame(&mut writer, &EngineServerFrame::Ping).await?;
            }
            entry = subscription.recv() => {
                match entry {
                    Ok(entry) => {
                        if entry.seq <= written {
                            continue;
                        }
                        written = written.max(entry.seq);
                        write_encoded_frame(&mut writer, &entry.frame).await?;
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => return Ok(()),
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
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
    let result =
        serve_remote_engine(listener, identity.token, identity.node, node_name, engine).await;
    let _ = std::fs::remove_file(daemon_file(&root));
    result
}

fn tcp_address(endpoint: &str) -> &str {
    endpoint.strip_prefix("tcp://").unwrap_or(endpoint)
}

async fn connect_and_hello(
    endpoint: &str,
    token: &str,
    client: &str,
    after_seq: Option<u64>,
) -> Result<(TcpStream, EngineServerFrame)> {
    let mut stream =
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(tcp_address(endpoint))).await??;
    stream.set_nodelay(true)?;
    write_frame(
        &mut stream,
        &EngineClientFrame::Hello {
            token: token.to_owned(),
            protocol: REMOTE_ENGINE_PROTOCOL,
            client: client.to_owned(),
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
        EngineServerFrame::Event { .. } | EngineServerFrame::Ping => {
            bail!("remote engine sent an event before handshake")
        }
    }
}

pub async fn ping_remote(endpoint: &str, token: &str) -> Result<EngineServerFrame> {
    let (_, hello) = connect_and_hello(endpoint, token, "hyperlattice-cli", None).await?;
    Ok(hello)
}

pub async fn stop_remote(endpoint: &str, token: &str) -> Result<()> {
    let (mut stream, _) = connect_and_hello(endpoint, token, "hyperlattice-cli", None).await?;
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
    mut reader: OwnedReadHalf,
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
    let mut after_seq = None::<u64>;
    let mut backoff = Duration::from_millis(200);
    let mut was_connected = false;
    loop {
        let connected = connect_and_hello(
            &options.endpoint,
            &options.token,
            &options.client,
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
        let (reader, writer) = stream.into_split();
        let (connection_sender, mut connection_inbox) = mpsc::unbounded_channel();
        tokio::spawn(read_connection(reader, connection_sender));
        let disconnected = run_remote_connection(
            writer,
            &mut inbox,
            &mut connection_inbox,
            &events,
            &mut after_seq,
        )
        .await;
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

async fn write_command(writer: &mut OwnedWriteHalf, command: EngineCommand) -> Result<()> {
    write_frame(writer, &EngineClientFrame::Command(command)).await
}

async fn run_remote_connection(
    mut writer: OwnedWriteHalf,
    inbox: &mut mpsc::UnboundedReceiver<EngineCommand>,
    connection_inbox: &mut mpsc::UnboundedReceiver<ConnectionMessage>,
    events: &mpsc::UnboundedSender<EngineEvent>,
    after_seq: &mut Option<u64>,
) -> bool {
    loop {
        tokio::select! {
            command = inbox.recv() => {
                let Some(command) = command else {
                    return false;
                };
                if matches!(command, EngineCommand::Shutdown) {
                    return false;
                }
                if write_command(&mut writer, command).await.is_err() {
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

    #[test]
    fn client_frames_encode_within_remote_limit() {
        frame_roundtrip(EngineClientFrame::Stop);
    }

    #[test]
    fn journal_replays_only_missed_contiguous_events() {
        let mut journal = Journal::default();
        for seq in 1..=4 {
            journal.push(
                Arc::new(JournalEntry {
                    seq,
                    frame: Arc::new(vec![seq as u8]),
                }),
                false,
            );
        }
        let replay = journal.replay(Some(2));
        let sequences: Vec<_> = replay.iter().map(|entry| entry.seq).collect();
        assert_eq!(sequences, vec![3, 4]);
    }

    #[test]
    fn journal_resynchronizes_when_a_gap_is_detected() {
        let mut journal = Journal::default();
        for seq in 3..=4 {
            journal.push(
                Arc::new(JournalEntry {
                    seq,
                    frame: Arc::new(vec![seq as u8]),
                }),
                false,
            );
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
        let result = connect_and_hello(&endpoint, "wrong", "test", None).await;
        assert!(result.is_err());
        server.abort();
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
            journal.push(Arc::new(JournalEntry { seq, frame }), false);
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

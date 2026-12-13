use crate::model::{Event, PaneId};
use crate::render::{
    Snapshot, apply_snapshot_delta, decode_snapshot, decode_snapshot_lz4, decode_snapshot_zstd_with,
};
use crate::server::{connect_stream, read_server_file, start_detached};
use crate::wire::{self, Frame, Request, RequestEnvelope, Response, ResponseEnvelope};
use bytes::Bytes;
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

type Pending<T> = Mutex<HashMap<u64, oneshot::Sender<T>>>;
type PendingRequests = Arc<Pending<Result<Response, String>>>;
type PendingInputs = Arc<Pending<bool>>;

// The reader removes completed replies. The waiting future owns cleanup if
// it is cancelled, times out, or fails before a reply arrives.
struct PendingReply<'a, T> {
    pending: &'a Pending<T>,
    id: u64,
    receiver: oneshot::Receiver<T>,
}

impl<'a, T> PendingReply<'a, T> {
    fn register(pending: &'a Pending<T>, id: u64) -> Self {
        let (sender, receiver) = oneshot::channel();
        pending.lock().unwrap().insert(id, sender);
        Self {
            pending,
            id,
            receiver,
        }
    }
}

impl<T> Drop for PendingReply<'_, T> {
    fn drop(&mut self) {
        if !self.receiver.is_terminated() {
            self.pending.lock().unwrap().remove(&self.id);
        }
    }
}

type TransportReader = Box<dyn AsyncRead + Unpin + Send>;
type TransportWriter = Box<dyn AsyncWrite + Unpin + Send>;

struct Transport {
    reader: TransportReader,
    writer: TransportWriter,
    _child: Option<tokio::process::Child>,
}

const OUTPUT_QUEUE_FRAMES: usize = 8;
const OUTPUT_PENDING_ALIAS_STREAMS: usize = 16;
const OUTPUT_PENDING_ALIAS_WIRE_BYTES: usize = 256 * 1024;
const SSH_CONTROL_PERSIST_SECONDS: i64 = 600;

#[derive(Clone, Copy)]
enum OutputCompression {
    Lz4,
    Zstd,
}

thread_local! {
    static OUTPUT_ZSTD_DECOMPRESSOR: std::cell::RefCell<
        Option<zstd::bulk::Decompressor<'static>>,
    > = const { std::cell::RefCell::new(None) };
}

fn decode_output_zstd(compressed: &[u8]) -> Option<Vec<u8>> {
    OUTPUT_ZSTD_DECOMPRESSOR.with(|decompressor| {
        let mut decompressor = decompressor.borrow_mut();
        if decompressor.is_none() {
            *decompressor = zstd::bulk::Decompressor::new().ok();
        }
        wire::decode_zstd_frame_with(
            decompressor.as_mut()?,
            compressed,
            wire::MAX_OUTPUT_V2_UNCOMPRESSED,
        )
    })
}

#[derive(Clone)]
enum OutputData {
    Raw(Bytes),
    Compressed {
        codec: OutputCompression,
        compressed: std::sync::Arc<Mutex<Option<Bytes>>>,
        decompressed: std::sync::Arc<std::sync::OnceLock<Option<Bytes>>>,
    },
}

#[derive(Clone)]
pub struct OutputChunk {
    pub pane: String,
    data: OutputData,
    uncompressed_len: usize,
    pub wire_bytes: usize,
    pub compressed: bool,
    pub offset: Option<u64>,
}

impl OutputChunk {
    fn raw(
        pane: &str,
        bytes: Bytes,
        wire_bytes: usize,
        compressed: bool,
        offset: Option<u64>,
    ) -> Self {
        Self {
            pane: pane.to_owned(),
            uncompressed_len: bytes.len(),
            data: OutputData::Raw(bytes),
            wire_bytes,
            compressed,
            offset,
        }
    }

    fn compressed(
        pane: &str,
        codec: OutputCompression,
        compressed: Bytes,
        uncompressed_len: usize,
        wire_bytes: usize,
        offset: Option<u64>,
    ) -> Self {
        Self {
            pane: pane.to_owned(),
            uncompressed_len,
            data: OutputData::Compressed {
                codec,
                compressed: std::sync::Arc::new(Mutex::new(Some(compressed))),
                decompressed: std::sync::Arc::new(std::sync::OnceLock::new()),
            },
            wire_bytes,
            compressed: true,
            offset,
        }
    }

    pub fn len(&self) -> usize {
        self.uncompressed_len
    }

    pub fn is_empty(&self) -> bool {
        self.uncompressed_len == 0
    }

    pub fn bytes(&self) -> Option<Bytes> {
        let bytes = match &self.data {
            OutputData::Raw(bytes) => Some(bytes.clone()),
            OutputData::Compressed {
                codec,
                compressed,
                decompressed,
            } => {
                if let Some(cached) = decompressed.get() {
                    cached.clone()
                } else {
                    let compressed_bytes = compressed.lock().unwrap().clone()?;
                    let decoded = match codec {
                        OutputCompression::Lz4 => {
                            lz4_flex::block::decompress_size_prepended(&compressed_bytes)
                                .ok()
                                .map(Bytes::from)
                        }
                        OutputCompression::Zstd => {
                            decode_output_zstd(&compressed_bytes).map(Bytes::from)
                        }
                    };
                    let _ = decompressed.set(decoded);
                    compressed.lock().unwrap().take();
                    decompressed.get()?.clone()
                }
            }
        }?;
        (bytes.len() == self.uncompressed_len).then_some(bytes)
    }
}

struct OutputAliasState {
    aliases: HashMap<u64, String>,
    pending: HashMap<u64, VecDeque<OutputChunk>>,
    pending_wire_bytes: usize,
}

#[derive(Clone)]
struct OutputSubscriberState {
    sender: mpsc::Sender<OutputChunk>,
    pane: Arc<Mutex<Option<String>>>,
}

impl OutputSubscriberState {
    fn wants(&self, pane: &str) -> bool {
        self.pane
            .lock()
            .unwrap()
            .as_ref()
            .is_none_or(|filter| filter == pane)
    }
}

pub struct OutputSubscription {
    receiver: mpsc::Receiver<OutputChunk>,
    pane: Arc<Mutex<Option<String>>>,
}

impl OutputSubscription {
    pub fn set_pane(&self, pane: &str) {
        *self.pane.lock().unwrap() = Some(pane.to_owned());
    }

    pub async fn recv(&mut self) -> Option<OutputChunk> {
        self.receiver.recv().await
    }

    pub fn try_recv(&mut self) -> Result<OutputChunk, mpsc::error::TryRecvError> {
        self.receiver.try_recv()
    }
}

struct OutputHub {
    subscribers: Mutex<Vec<OutputSubscriberState>>,
    aliases: Mutex<OutputAliasState>,
}

impl OutputHub {
    fn new() -> Self {
        Self {
            subscribers: Mutex::new(Vec::new()),
            aliases: Mutex::new(OutputAliasState {
                aliases: HashMap::new(),
                pending: HashMap::new(),
                pending_wire_bytes: 0,
            }),
        }
    }

    fn bind_stream(&self, stream: u64, mut chunk: OutputChunk) -> Option<OutputChunk> {
        let mut aliases = self.aliases.lock().unwrap();
        if let Some(pane) = aliases.aliases.get(&stream) {
            chunk.pane = pane.clone();
            return Some(chunk);
        }
        if aliases.pending_wire_bytes + chunk.wire_bytes > OUTPUT_PENDING_ALIAS_WIRE_BYTES {
            return None;
        }
        if !aliases.pending.contains_key(&stream)
            && aliases.pending.len() >= OUTPUT_PENDING_ALIAS_STREAMS
        {
            return None;
        }
        aliases.pending_wire_bytes += chunk.wire_bytes;
        aliases.pending.entry(stream).or_default().push_back(chunk);
        None
    }

    fn register_stream_pane(&self, pane: &str) -> Vec<OutputChunk> {
        let stream = wire::output_stream_id(pane);
        let mut aliases = self.aliases.lock().unwrap();
        aliases.aliases.insert(stream, pane.to_owned());
        let mut chunks: Vec<_> = aliases
            .pending
            .remove(&stream)
            .into_iter()
            .flatten()
            .collect();
        aliases.pending_wire_bytes = aliases
            .pending_wire_bytes
            .saturating_sub(chunks.iter().map(|chunk| chunk.wire_bytes).sum::<usize>());
        for chunk in &mut chunks {
            chunk.pane = pane.to_owned();
        }
        chunks
    }

    fn subscribe(&self) -> OutputSubscription {
        let (sender, receiver) = mpsc::channel(OUTPUT_QUEUE_FRAMES);
        let pane = Arc::new(Mutex::new(None));
        let mut subscribers = self.subscribers.lock().unwrap();
        subscribers.retain(|subscriber| !subscriber.sender.is_closed());
        subscribers.push(OutputSubscriberState {
            sender,
            pane: Arc::clone(&pane),
        });
        OutputSubscription { receiver, pane }
    }

    async fn send(&self, chunk: OutputChunk) {
        if chunk.offset.is_some() && !chunk.is_empty() {
            let mut subscribers = self.subscribers.lock().unwrap();
            subscribers.retain(|subscriber| !subscriber.sender.is_closed());
            for subscriber in subscribers.iter() {
                if subscriber.wants(&chunk.pane) {
                    let _ = subscriber.sender.try_send(chunk.clone());
                }
            }
            subscribers.retain(|subscriber| !subscriber.sender.is_closed());
            return;
        }
        let senders = {
            let mut subscribers = self.subscribers.lock().unwrap();
            subscribers.retain(|subscriber| !subscriber.sender.is_closed());
            subscribers
                .iter()
                .filter(|subscriber| subscriber.wants(&chunk.pane))
                .cloned()
                .collect::<Vec<_>>()
        };
        if senders.is_empty() {
            return;
        }
        let mut failed = false;
        for subscriber in senders {
            if chunk.offset.is_some() {
                let sender = subscriber.sender.clone();
                let chunk = chunk.clone();
                tokio::spawn(async move {
                    let _ = sender.send(chunk).await;
                });
            } else {
                failed |= subscriber.sender.send(chunk.clone()).await.is_err();
            }
        }
        if failed {
            self.subscribers
                .lock()
                .unwrap()
                .retain(|subscriber| !subscriber.sender.is_closed());
        }
    }
}

async fn send_stream_output(outputs: &Arc<OutputHub>, stream: u64, chunk: OutputChunk) {
    if let Some(chunk) = outputs.bind_stream(stream, chunk) {
        outputs.send(chunk).await;
    }
}

fn response_output_panes(response: &Response) -> Vec<String> {
    match response {
        Response::CreatedSession(created) => created
            .pane_ids
            .iter()
            .map(|pane| pane.to_string())
            .collect(),
        Response::CreatedPane(created) => created
            .pane_ids
            .iter()
            .map(|pane| pane.to_string())
            .collect(),
        Response::Capture(capture) => vec![capture.pane.to_string()],
        _ => Vec::new(),
    }
}

#[derive(Clone)]
struct NodeStatusIdentity {
    node: Option<Arc<crate::model::NodeInfo>>,
    endpoint: Arc<str>,
    os: Arc<str>,
    arch: Arc<str>,
}

impl NodeStatusIdentity {
    fn from_status(status: &wire::NodeStatus) -> Self {
        Self {
            node: status.node.clone(),
            endpoint: Arc::clone(&status.endpoint),
            os: Arc::clone(&status.os),
            arch: Arc::clone(&status.arch),
        }
    }

    fn into_status(self, dynamic: wire::NodeStatusDynamic) -> wire::NodeStatus {
        wire::NodeStatus {
            node: self.node,
            endpoint: self.endpoint,
            os: self.os,
            arch: self.arch,
            sessions: dynamic.sessions,
            panes: dynamic.panes,
            active_panes: dynamic.active_panes,
            memory_bytes: dynamic.memory_bytes,
        }
    }
}

pub struct MuxClient {
    writer: tokio::sync::Mutex<TransportWriter>,
    _transport_child: Option<tokio::process::Child>,
    pending: PendingRequests,
    pending_inputs: PendingInputs,
    next: AtomicU64,
    next_input: AtomicU64,
    input_v2: bool,
    input_lz4: bool,
    connected: Arc<AtomicBool>,
    ping_cache: tokio::sync::Mutex<Option<(std::time::Instant, std::time::Duration)>>,
    events: broadcast::Sender<Event>,
    outputs: Arc<OutputHub>,
    snapshots: watch::Sender<Option<Snapshot>>,
    server_capabilities: Vec<String>,
    node_status_identity: Arc<Mutex<Option<NodeStatusIdentity>>>,
    read_task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
async fn connect_local_unix(socket: &Path, token: &str) -> Result<MuxClient> {
    let stream = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        tokio::net::UnixStream::connect(socket),
    )
    .await??;
    let (reader, writer) = tokio::io::split(stream);
    let transport = Transport {
        reader: Box::new(reader),
        writer: Box::new(writer),
        _child: None,
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        MuxClient::connect_transport(transport, token),
    )
    .await?
}

impl Drop for MuxClient {
    fn drop(&mut self) {
        self.read_task.abort();
    }
}

impl MuxClient {
    pub async fn connect_root(root: &Path, autostart: bool) -> Result<Self> {
        if autostart {
            ensure_server(root).await?;
        }
        let file = read_server_file(root).ok_or_else(|| eyre!("mux server is not running"))?;
        #[cfg(unix)]
        {
            let socket = root.join("control.sock");
            if socket.exists()
                && let Ok(client) = connect_local_unix(&socket, &file.token).await
            {
                return Ok(client);
            }
        }
        Self::connect(&file.endpoint, &file.token).await
    }

    pub async fn connect_ssh_existing(endpoint: &str) -> Result<Self> {
        connect_ssh_once(endpoint).await
    }

    pub async fn connect_ssh(endpoint: &str) -> Result<Self> {
        match connect_ssh_once(endpoint).await {
            Ok(client) => Ok(client),
            Err(error) => {
                if !start_ssh_server(endpoint).await {
                    return Err(error);
                }
                let mut token = None;
                for _ in 0..50 {
                    if let Ok(found) = discover_ssh_token(endpoint)
                        .await
                        .map_err(eyre::Error::from)
                    {
                        token = Some(found);
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
                let token = token.ok_or(error)?;
                let transport = open_transport(endpoint).await?;
                let client = Self::connect_transport(transport, &token).await?;
                save_ssh_connection_cache(endpoint, &token, cached_ssh_forward_socket(endpoint));
                warm_ssh_forward_cache(endpoint, &token);
                Ok(client)
            }
        }
    }

    pub async fn connect(endpoint: &str, token: &str) -> Result<Self> {
        let transport = open_transport(endpoint).await?;
        Self::connect_transport(transport, token).await
    }

    async fn connect_transport(transport: Transport, token: &str) -> Result<Self> {
        let Transport {
            mut reader,
            mut writer,
            _child,
        } = transport;
        wire::write_frame(
            &mut writer,
            &Frame::json(
                wire::FRAME_HELLO,
                &wire::Hello {
                    token: token.to_owned(),
                    protocol: crate::model::PROTOCOL_VERSION,
                    client: "hyperlattice-cli".into(),
                    capabilities: vec![
                        wire::CAPABILITY_OUTPUT_LZ4.into(),
                        wire::CAPABILITY_OUTPUT_ZSTD.into(),
                        wire::CAPABILITY_OUTPUT_V2.into(),
                        wire::CAPABILITY_OUTPUT_V3.into(),
                        wire::CAPABILITY_STREAM_RESUME.into(),
                        wire::CAPABILITY_STREAM_BINARY.into(),
                        wire::CAPABILITY_STREAM_METADATA.into(),
                        wire::CAPABILITY_SNAPSHOT_LZ4.into(),
                        wire::CAPABILITY_SNAPSHOT_ZSTD.into(),
                        wire::CAPABILITY_SNAPSHOT_DELTA.into(),
                        wire::CAPABILITY_CAPTURE_ZSTD.into(),
                        wire::CAPABILITY_CAPTURE_BINARY.into(),
                        wire::CAPABILITY_INPUT_V2.into(),
                        wire::CAPABILITY_INPUT_LZ4.into(),
                        wire::CAPABILITY_EVENT_BATCH_ZSTD.into(),
                        wire::CAPABILITY_NODE_STATUS.into(),
                        wire::CAPABILITY_STATUS_BINARY.into(),
                        wire::CAPABILITY_STATUS_COMPACT.into(),
                    ],
                },
            )?,
        )
        .await?;
        let hello = wire::read_frame(&mut reader)
            .await?
            .ok_or_else(|| eyre!("mux server closed during handshake"))?;
        if hello.kind != wire::FRAME_HELLO_OK {
            bail!("mux server rejected the handshake");
        }
        let server_capabilities = hello
            .parse_json::<wire::HelloOk>()
            .map(|hello| hello.capabilities)
            .unwrap_or_default();
        let input_v2 = server_capabilities
            .iter()
            .any(|capability| capability == wire::CAPABILITY_INPUT_V2);
        let input_lz4 = server_capabilities
            .iter()
            .any(|capability| capability == wire::CAPABILITY_INPUT_LZ4);
        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let pending_inputs: PendingInputs = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(256);
        let outputs = Arc::new(OutputHub::new());
        let (snapshots, _) = watch::channel(None);
        let read_pending = Arc::clone(&pending);
        let read_pending_inputs = Arc::clone(&pending_inputs);
        let connected = Arc::new(AtomicBool::new(true));
        let read_connected = Arc::clone(&connected);
        let read_events = events.clone();
        let read_outputs = Arc::clone(&outputs);
        let read_snapshots = snapshots.clone();
        let node_status_identity = Arc::new(Mutex::new(None));
        let read_node_status_identity = Arc::clone(&node_status_identity);
        let read_task = tokio::spawn(async move {
            let mut current_snapshot = None;
            let mut zstd_decompressor = None;
            let mut binary_captures = HashMap::new();
            loop {
                let frame = match wire::read_frame(&mut reader).await {
                    Ok(Some(frame)) => frame,
                    _ => break,
                };
                match frame.kind {
                    wire::FRAME_RESPONSE => {
                        if let Ok(mut envelope) = frame.parse_json::<ResponseEnvelope>() {
                            if let Some(Response::Capture(capture)) = envelope.response.as_mut()
                                && capture.binary
                            {
                                capture.binary_bytes = binary_captures.remove(&envelope.request_id);
                            }
                            if let Some(response) = envelope.response.as_ref() {
                                for pane in response_output_panes(response) {
                                    for chunk in read_outputs.register_stream_pane(&pane) {
                                        read_outputs.send(chunk).await;
                                    }
                                }
                            }
                            let sender = read_pending.lock().unwrap().remove(&envelope.request_id);
                            if let Some(sender) = sender {
                                let result = match (envelope.response, envelope.error) {
                                    (Some(response), _) => Ok(response),
                                    (_, Some(error)) => Err(error),
                                    _ => Err("empty mux response".into()),
                                };
                                let _ = sender.send(result);
                            }
                        }
                    }
                    wire::FRAME_INPUT_ACK => {
                        if let Some(sequence) = wire::decode_input_ack(&frame.payload)
                            && let Some(sender) =
                                read_pending_inputs.lock().unwrap().remove(&sequence)
                        {
                            let _ = sender.send(true);
                        }
                    }
                    wire::FRAME_INPUT_NACK => {
                        if let Some(sequence) = wire::decode_input_ack(&frame.payload)
                            && let Some(sender) =
                                read_pending_inputs.lock().unwrap().remove(&sequence)
                        {
                            let _ = sender.send(false);
                        }
                    }
                    wire::FRAME_NODE_STATUS_RESPONSE => {
                        if let Some((request_id, status)) =
                            wire::decode_node_status_response(&frame.payload)
                        {
                            *read_node_status_identity.lock().unwrap() =
                                Some(NodeStatusIdentity::from_status(&status));
                            let sender = read_pending.lock().unwrap().remove(&request_id);
                            if let Some(sender) = sender {
                                let _ = sender.send(Ok(Response::NodeStatus(status)));
                            }
                        }
                    }
                    wire::FRAME_NODE_STATUS_COMPACT_RESPONSE => {
                        if let Some((request_id, dynamic)) =
                            wire::decode_node_status_compact_response(&frame.payload)
                        {
                            let identity = read_node_status_identity.lock().unwrap().clone();
                            let sender = read_pending.lock().unwrap().remove(&request_id);
                            if let Some(sender) = sender {
                                let result =
                                    identity.map_or_else(
                                        || {
                                            Err("compact mux node status arrived before identity"
                                                .into())
                                        },
                                        |identity| {
                                            Ok(Response::NodeStatus(identity.into_status(dynamic)))
                                        },
                                    );
                                let _ = sender.send(result);
                            }
                        }
                    }
                    wire::FRAME_STREAM_RESPONSE => {
                        if let Some((request_id, capture)) =
                            wire::decode_stream_response(&frame.payload)
                        {
                            for chunk in read_outputs.register_stream_pane(capture.pane.as_str()) {
                                read_outputs.send(chunk).await;
                            }
                            let sender = read_pending.lock().unwrap().remove(&request_id);
                            if let Some(sender) = sender {
                                let _ = sender.send(Ok(Response::Capture(capture)));
                            }
                        }
                    }
                    wire::FRAME_CAPTURE_BINARY => {
                        if let Some((request_id, bytes)) =
                            wire::decode_capture_binary(&frame.payload)
                        {
                            binary_captures.insert(request_id, bytes);
                        }
                    }
                    wire::FRAME_EVENT => {
                        if let Ok(event) = frame.parse_json::<Event>() {
                            let _ = read_events.send(event);
                        }
                    }
                    wire::FRAME_EVENT_BATCH_ZSTD => {
                        if zstd_decompressor.is_none() {
                            zstd_decompressor = zstd::bulk::Decompressor::new().ok();
                        }
                        if let Some(frames) = zstd_decompressor.as_mut().and_then(|decompressor| {
                            wire::decode_event_batch_zstd_with(decompressor, &frame.payload)
                        }) {
                            for (index, frame) in frames.into_iter().enumerate() {
                                if let Ok(event) = frame.parse_json::<Event>() {
                                    let _ = read_events.send(event);
                                }
                                if index % 32 == 31 {
                                    tokio::task::yield_now().await;
                                }
                            }
                        }
                    }
                    wire::FRAME_SNAPSHOT => {
                        if let Some(snapshot) = decode_snapshot(&frame.payload) {
                            current_snapshot = Some(snapshot.clone());
                            read_snapshots.send_replace(Some(snapshot));
                        }
                    }
                    wire::FRAME_SNAPSHOT_LZ4 => {
                        if let Some(payload) = decode_snapshot_lz4(&frame.payload)
                            && let Some(snapshot) = decode_snapshot(&payload)
                        {
                            current_snapshot = Some(snapshot.clone());
                            read_snapshots.send_replace(Some(snapshot));
                        }
                    }
                    wire::FRAME_SNAPSHOT_ZSTD => {
                        if zstd_decompressor.is_none() {
                            zstd_decompressor = zstd::bulk::Decompressor::new().ok();
                        }
                        if let Some(payload) = zstd_decompressor.as_mut().and_then(|decompressor| {
                            decode_snapshot_zstd_with(decompressor, &frame.payload)
                        }) && let Some(snapshot) = decode_snapshot(&payload)
                        {
                            current_snapshot = Some(snapshot.clone());
                            read_snapshots.send_replace(Some(snapshot));
                        }
                    }
                    wire::FRAME_SNAPSHOT_DELTA => {
                        if let Some(next) = current_snapshot
                            .as_ref()
                            .and_then(|previous| apply_snapshot_delta(previous, &frame.payload))
                        {
                            current_snapshot = Some(next.clone());
                            read_snapshots.send_replace(Some(next));
                        }
                    }
                    wire::FRAME_SNAPSHOT_DELTA_LZ4 => {
                        if let Some(delta) = decode_snapshot_lz4(&frame.payload)
                            && let Some(next) = current_snapshot
                                .as_ref()
                                .and_then(|previous| apply_snapshot_delta(previous, &delta))
                        {
                            current_snapshot = Some(next.clone());
                            read_snapshots.send_replace(Some(next));
                        }
                    }
                    wire::FRAME_SNAPSHOT_DELTA_ZSTD => {
                        if zstd_decompressor.is_none() {
                            zstd_decompressor = zstd::bulk::Decompressor::new().ok();
                        }
                        if let Some(delta) = zstd_decompressor.as_mut().and_then(|decompressor| {
                            decode_snapshot_zstd_with(decompressor, &frame.payload)
                        }) && let Some(next) = current_snapshot
                            .as_ref()
                            .and_then(|previous| apply_snapshot_delta(previous, &delta))
                        {
                            current_snapshot = Some(next.clone());
                            read_snapshots.send_replace(Some(next));
                        }
                    }
                    wire::FRAME_OUTPUT => {
                        if let Some((pane, bytes)) = wire::decode_output(&frame.payload) {
                            read_outputs
                                .send(OutputChunk::raw(
                                    pane,
                                    bytes,
                                    frame.payload.len() + 5,
                                    false,
                                    None,
                                ))
                                .await;
                        }
                    }
                    wire::FRAME_OUTPUT_LZ4 => {
                        let Some(uncompressed_bytes) = frame
                            .payload
                            .get(..4)
                            .map(|prefix| u32::from_le_bytes(prefix.try_into().unwrap()) as usize)
                        else {
                            continue;
                        };
                        if uncompressed_bytes > wire::MAX_FRAME {
                            continue;
                        }
                        if let Ok(decompressed) =
                            lz4_flex::block::decompress_size_prepended(&frame.payload)
                        {
                            let decompressed = Bytes::from(decompressed);
                            if let Some((pane, bytes)) = wire::decode_output(&decompressed) {
                                read_outputs
                                    .send(OutputChunk::raw(
                                        pane,
                                        bytes,
                                        frame.payload.len() + 5,
                                        true,
                                        None,
                                    ))
                                    .await;
                            }
                        }
                    }
                    wire::FRAME_OUTPUT_V2 => {
                        if let Some((pane, offset, bytes)) = wire::decode_output_seq(&frame.payload)
                        {
                            read_outputs
                                .send(OutputChunk::raw(
                                    pane,
                                    bytes,
                                    frame.payload.len() + 5,
                                    false,
                                    Some(offset),
                                ))
                                .await;
                        }
                    }
                    wire::FRAME_OUTPUT_V2_LZ4 => {
                        if let Some((pane, offset, compressed)) =
                            wire::decode_output_seq(&frame.payload)
                        {
                            let Some(uncompressed_bytes) = compressed.get(..4).map(|prefix| {
                                u32::from_le_bytes(prefix.try_into().unwrap()) as usize
                            }) else {
                                continue;
                            };
                            if uncompressed_bytes > wire::MAX_OUTPUT_V2_UNCOMPRESSED {
                                continue;
                            }
                            read_outputs
                                .send(OutputChunk::compressed(
                                    pane,
                                    OutputCompression::Lz4,
                                    compressed,
                                    uncompressed_bytes,
                                    frame.payload.len() + 5,
                                    Some(offset),
                                ))
                                .await;
                        }
                    }
                    wire::FRAME_OUTPUT_V2_ZSTD => {
                        if let Some((pane, offset, compressed)) =
                            wire::decode_output_seq(&frame.payload)
                        {
                            let Ok(Some(uncompressed_bytes)) =
                                zstd::zstd_safe::get_frame_content_size(&compressed)
                            else {
                                continue;
                            };
                            if uncompressed_bytes > wire::MAX_OUTPUT_V2_UNCOMPRESSED as u64 {
                                continue;
                            }
                            read_outputs
                                .send(OutputChunk::compressed(
                                    pane,
                                    OutputCompression::Zstd,
                                    compressed,
                                    uncompressed_bytes as usize,
                                    frame.payload.len() + 5,
                                    Some(offset),
                                ))
                                .await;
                        }
                    }
                    wire::FRAME_OUTPUT_V3 => {
                        if let Some((stream, offset, bytes)) =
                            wire::decode_output_stream(&frame.payload)
                        {
                            send_stream_output(
                                &read_outputs,
                                stream,
                                OutputChunk::raw(
                                    "",
                                    bytes,
                                    frame.payload.len() + 5,
                                    false,
                                    Some(offset),
                                ),
                            )
                            .await;
                        }
                    }
                    wire::FRAME_OUTPUT_V3_LZ4 => {
                        if let Some((stream, offset, compressed)) =
                            wire::decode_output_stream(&frame.payload)
                        {
                            let Some(uncompressed_bytes) = compressed.get(..4).map(|prefix| {
                                u32::from_le_bytes(prefix.try_into().unwrap()) as usize
                            }) else {
                                continue;
                            };
                            if uncompressed_bytes > wire::MAX_OUTPUT_V2_UNCOMPRESSED {
                                continue;
                            }
                            send_stream_output(
                                &read_outputs,
                                stream,
                                OutputChunk::compressed(
                                    "",
                                    OutputCompression::Lz4,
                                    compressed,
                                    uncompressed_bytes,
                                    frame.payload.len() + 5,
                                    Some(offset),
                                ),
                            )
                            .await;
                        }
                    }
                    wire::FRAME_OUTPUT_V3_ZSTD => {
                        if let Some((stream, offset, compressed)) =
                            wire::decode_output_stream(&frame.payload)
                        {
                            let Ok(Some(uncompressed_bytes)) =
                                zstd::zstd_safe::get_frame_content_size(&compressed)
                            else {
                                continue;
                            };
                            if uncompressed_bytes > wire::MAX_OUTPUT_V2_UNCOMPRESSED as u64 {
                                continue;
                            }
                            send_stream_output(
                                &read_outputs,
                                stream,
                                OutputChunk::compressed(
                                    "",
                                    OutputCompression::Zstd,
                                    compressed,
                                    uncompressed_bytes as usize,
                                    frame.payload.len() + 5,
                                    Some(offset),
                                ),
                            )
                            .await;
                        }
                    }
                    _ => {}
                }
            }
            for (_, sender) in read_pending.lock().unwrap().drain() {
                let _ = sender.send(Err("mux server disconnected".into()));
            }
            read_pending_inputs.lock().unwrap().clear();
            read_connected.store(false, Ordering::Relaxed);
            let _ = read_events.send(Event::new("mux_disconnected"));
        });
        Ok(Self {
            writer: tokio::sync::Mutex::new(writer),
            _transport_child: _child,
            pending,
            pending_inputs,
            next: AtomicU64::new(1),
            next_input: AtomicU64::new(1),
            input_v2,
            input_lz4,
            connected,
            ping_cache: tokio::sync::Mutex::new(None),
            events,
            outputs,
            snapshots,
            server_capabilities,
            node_status_identity,
            read_task,
        })
    }

    pub fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub async fn ping_coalesced(
        &self,
        fresh_for: std::time::Duration,
    ) -> Result<std::time::Duration> {
        let mut cache = self.ping_cache.lock().await;
        if let Some((measured_at, round_trip)) = cache.as_ref()
            && measured_at.elapsed() < fresh_for
        {
            return Ok(*round_trip);
        }
        let started = std::time::Instant::now();
        match self.request(Request::Ping).await? {
            Response::Pong => {
                let round_trip = started.elapsed();
                *cache = Some((std::time::Instant::now(), round_trip));
                Ok(round_trip)
            }
            _ => Err(eyre!("unexpected mux ping response")),
        }
    }

    pub fn supports_capability(&self, capability: &str) -> bool {
        self.server_capabilities
            .iter()
            .any(|server| server == capability)
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed) && !self.read_task.is_finished()
    }

    pub async fn request(&self, op: Request) -> Result<Response> {
        let request_id = self.next.fetch_add(1, Ordering::Relaxed);
        let binary_node_status = matches!(op, Request::NodeStatus)
            && self.supports_capability(wire::CAPABILITY_STATUS_BINARY);
        let compact_node_status = binary_node_status
            && self.supports_capability(wire::CAPABILITY_STATUS_COMPACT)
            && self.node_status_identity.lock().unwrap().is_some();
        let frame = if binary_node_status {
            wire::encode_node_status_request_mode(request_id, compact_node_status)
        } else {
            Frame::json(wire::FRAME_REQUEST, &RequestEnvelope { request_id, op })?
        };
        let mut reply = PendingReply::register(&self.pending, request_id);
        {
            let mut writer = self.writer.lock().await;
            wire::write_frame(&mut *writer, &frame).await?;
        }
        (&mut reply.receiver)
            .await
            .map_err(|_| eyre!("mux response task stopped"))?
            .map_err(|error| eyre!(error))
    }

    pub async fn input(&self, pane: &PaneId, bytes: &[u8]) -> Result<()> {
        self.input_inner(pane, bytes, None).await
    }

    pub async fn input_reliable(
        &self,
        pane: &PaneId,
        bytes: &[u8],
        timeout: std::time::Duration,
    ) -> Result<()> {
        self.input_inner(pane, bytes, Some(timeout)).await
    }

    async fn input_inner(
        &self,
        pane: &PaneId,
        bytes: &[u8],
        ack_timeout: Option<std::time::Duration>,
    ) -> Result<()> {
        if self.input_v2 {
            let sequence = self.next_input.fetch_add(1, Ordering::Relaxed);
            let compressed = (self.input_lz4 && (64..=1024 * 1024).contains(&bytes.len()))
                .then(|| {
                    let compressed = lz4_flex::block::compress_prepend_size(bytes);
                    (compressed.len() < bytes.len()).then_some(compressed)
                })
                .flatten();
            let payload = wire::encode_input_v2(
                wire::output_stream_id(pane.as_str()),
                sequence,
                compressed.as_deref().unwrap_or(bytes),
            );
            if payload.len() + 5 > wire::MAX_FRAME {
                bail!("mux input frame is too large");
            }
            let frame = Frame {
                kind: if compressed.is_some() {
                    wire::FRAME_INPUT_V2_LZ4
                } else {
                    wire::FRAME_INPUT_V2
                },
                payload,
            };
            let write = async {
                let mut writer = self.writer.lock().await;
                match wire::write_frame(&mut *writer, &frame).await {
                    Ok(()) => writer.flush().await,
                    Err(error) => Err(error),
                }
            };
            if let Some(timeout) = ack_timeout {
                let mut reply = PendingReply::register(&self.pending_inputs, sequence);
                tokio::time::timeout(timeout, write).await.map_err(|_| {
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "mux input write timed out")
                })??;
                match tokio::time::timeout(timeout, &mut reply.receiver).await {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => return Err(InputDeliveryError::Rejected.into()),
                    _ => return Err(InputDeliveryError::Unacknowledged.into()),
                }
            } else {
                write.await?;
            }
            return Ok(());
        }

        let id = pane.as_str().as_bytes();
        let payload_len = 2_usize
            .checked_add(id.len())
            .and_then(|len| len.checked_add(bytes.len()))
            .ok_or_else(|| eyre!("mux input frame is too large"))?;
        if payload_len + 1 > wire::MAX_FRAME {
            bail!("mux input frame is too large");
        }
        let mut header = Vec::with_capacity(7 + id.len());
        header.extend_from_slice(&(payload_len as u32 + 1).to_le_bytes());
        header.push(wire::FRAME_INPUT);
        header.extend_from_slice(&(id.len() as u16).to_le_bytes());
        header.extend_from_slice(id);
        let mut writer = self.writer.lock().await;
        wire::write_two_parts(&mut *writer, &header, bytes).await?;
        writer.flush().await?;
        Ok(())
    }

    pub async fn detach(&self) -> Result<()> {
        let frame = Frame {
            kind: wire::FRAME_DETACH,
            payload: Bytes::new(),
        };
        let mut writer = self.writer.lock().await;
        wire::write_frame(&mut *writer, &frame).await?;
        Ok(())
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn outputs(&self) -> OutputSubscription {
        self.outputs.subscribe()
    }

    pub fn snapshots(&self) -> watch::Receiver<Option<Snapshot>> {
        self.snapshots.subscribe()
    }
}

pub fn validate_ssh_endpoint(endpoint: &str) -> Result<()> {
    parse_ssh_endpoint(endpoint).map(|_| ())
}

pub fn ssh_endpoint_target(endpoint: &str) -> Result<(String, Option<String>)> {
    let (target, port, _) = parse_ssh_endpoint(endpoint)?;
    Ok((target, port))
}

fn parse_ssh_endpoint(endpoint: &str) -> Result<(String, Option<String>, String)> {
    let Some(rest) = endpoint.strip_prefix("ssh://") else {
        bail!("not an ssh endpoint");
    };
    let (target, path) = rest.split_once('/').unwrap_or((rest, ""));
    if target.is_empty()
        || target.starts_with('-')
        || target.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        bail!("invalid ssh mux endpoint target");
    }
    let remote = if path.is_empty() {
        "127.0.0.1:7411".to_owned()
    } else {
        path.trim_start_matches('/').to_owned()
    };
    if remote.is_empty()
        || remote.contains('/')
        || remote.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        bail!("invalid ssh mux remote address");
    }
    let (login, hostport) = target
        .rsplit_once('@')
        .map_or((None, target), |(login, host)| (Some(login), host));
    let (host, port) = match hostport.rsplit_once(':') {
        Some((host, port))
            if !host.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
        {
            (host, Some(port.to_owned()))
        }
        _ => (hostport, None),
    };
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if host.is_empty() || host.starts_with('-') {
        bail!("invalid ssh mux endpoint host");
    }
    let target = match login {
        Some(login) => format!("{login}@{host}"),
        None => host.to_owned(),
    };
    Ok((target, port, remote))
}

fn canonicalize_loopback_remote(remote: String) -> String {
    let Some((host, port)) = remote.rsplit_once(':') else {
        return remote;
    };
    if host.eq_ignore_ascii_case("localhost") {
        format!("127.0.0.1:{port}")
    } else {
        remote
    }
}

fn save_ssh_forward_socket(endpoint: &str, token: &str, socket: PathBuf) {
    let Some(path) = ssh_connection_cache_file() else {
        return;
    };
    let mut cache: BTreeMap<String, SshConnectionCache> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let Some(entry) = cache.get_mut(endpoint) else {
        return;
    };
    if entry.token != token {
        return;
    }
    entry.forward_socket = Some(socket);
    entry.updated_at = chrono::Utc::now().timestamp();
    let Ok(bytes) = serde_json::to_vec(&cache) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if write_private_file(&tmp, &bytes).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

fn warm_ssh_forward_cache(endpoint: &str, token: &str) {
    let endpoint = endpoint.to_owned();
    let token = token.to_owned();
    tokio::spawn(async move {
        if let Some(socket) = ensure_ssh_forward(&endpoint, None).await {
            save_ssh_forward_socket(&endpoint, &token, socket);
        }
    });
}

async fn connect_ssh_once(endpoint: &str) -> Result<MuxClient> {
    if let Some(cached) = load_ssh_connection_cache(endpoint)
        && let Ok(client) = connect_ssh_cached(endpoint, &cached).await
    {
        return Ok(client);
    }

    if let Ok((proxy, token)) = open_ssh_proxy_transport(endpoint).await {
        // Open the direct channel before dropping the proxy so it can reuse the
        // proxy's SSH control master instead of paying for another handshake.
        let direct = open_transport(endpoint).await;
        drop(proxy);
        if let Ok(transport) = direct
            && let Ok(client) = MuxClient::connect_transport(transport, &token).await
        {
            save_ssh_connection_cache(endpoint, &token, cached_ssh_forward_socket(endpoint));
            warm_ssh_forward_cache(endpoint, &token);
            return Ok(client);
        }
    }

    let discovery = async move {
        discover_ssh_token(endpoint)
            .await
            .map_err(eyre::Error::from)
    };
    let transport = open_transport(endpoint);
    let (token, transport) = tokio::try_join!(discovery, transport)?;
    let client = MuxClient::connect_transport(transport, &token).await?;
    save_ssh_connection_cache(endpoint, &token, cached_ssh_forward_socket(endpoint));
    warm_ssh_forward_cache(endpoint, &token);
    Ok(client)
}

async fn connect_ssh_cached(endpoint: &str, cached: &SshConnectionCache) -> Result<MuxClient> {
    let Some(socket) = ensure_ssh_forward(endpoint, cached.forward_socket.as_deref()).await else {
        bail!("could not establish the cached SSH mux forwarding");
    };
    connect_ssh_forwarded(endpoint, cached, &socket).await
}

#[cfg(unix)]
async fn connect_ssh_forwarded(
    endpoint: &str,
    cached: &SshConnectionCache,
    socket: &Path,
) -> Result<MuxClient> {
    let stream = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        tokio::net::UnixStream::connect(socket),
    )
    .await??;
    let (reader, writer) = tokio::io::split(stream);
    let transport = Transport {
        reader: Box::new(reader),
        writer: Box::new(writer),
        _child: None,
    };
    let client = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        MuxClient::connect_transport(transport, &cached.token),
    )
    .await??;
    save_ssh_connection_cache(endpoint, &cached.token, Some(socket.to_path_buf()));
    Ok(client)
}

#[cfg(not(unix))]
async fn connect_ssh_forwarded(
    _endpoint: &str,
    _cached: &SshConnectionCache,
    _socket: &Path,
) -> Result<MuxClient> {
    bail!("cached SSH mux forwarding requires Unix sockets")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SshConnectionCache {
    token: String,
    forward_socket: Option<PathBuf>,
    #[serde(default)]
    updated_at: i64,
}

fn ssh_state_root() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os("HOME")?;
            let dir = PathBuf::from(home).join(".cache/hyperlattice/ssh");
            std::fs::create_dir_all(&dir).ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
            }
            Some(dir)
        })
}

fn ssh_connection_cache_file() -> Option<PathBuf> {
    Some(ssh_state_root()?.join("hyperlattice-connections.json"))
}

fn load_ssh_connection_cache(endpoint: &str) -> Option<SshConnectionCache> {
    let bytes = std::fs::read(ssh_connection_cache_file()?).ok()?;
    let cache: BTreeMap<String, SshConnectionCache> = serde_json::from_slice(&bytes).ok()?;
    let cached = cache.get(endpoint)?;
    let age = chrono::Utc::now().timestamp() - cached.updated_at;
    (0..=SSH_CONTROL_PERSIST_SECONDS + 5)
        .contains(&age)
        .then(|| cached.clone())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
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

fn cached_ssh_forward_socket(endpoint: &str) -> Option<PathBuf> {
    load_ssh_connection_cache(endpoint).and_then(|cache| cache.forward_socket)
}

fn save_ssh_connection_cache(endpoint: &str, token: &str, forward_socket: Option<PathBuf>) {
    let Some(path) = ssh_connection_cache_file() else {
        return;
    };
    let mut cache: BTreeMap<String, SshConnectionCache> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    cache.insert(
        endpoint.to_owned(),
        SshConnectionCache {
            token: token.to_owned(),
            forward_socket,
            updated_at: chrono::Utc::now().timestamp(),
        },
    );
    let Ok(bytes) = serde_json::to_vec(&cache) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if write_private_file(&tmp, &bytes).is_ok() {
        let _ = std::fs::rename(tmp, path);
    }
}

async fn start_ssh_server(endpoint: &str) -> bool {
    let Ok((target, port, remote)) = parse_ssh_endpoint(endpoint) else {
        return false;
    };
    let Some((host, listen_port)) = remote.rsplit_once(':') else {
        return false;
    };
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    let host = if host.eq_ignore_ascii_case("localhost") {
        "127.0.0.1"
    } else {
        host
    };
    let Ok(address) = host.parse::<std::net::IpAddr>() else {
        return false;
    };
    if !address.is_loopback() {
        return false;
    }
    if listen_port.parse::<u16>().is_err() || !listen_port.bytes().all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    let mut command = tokio::process::Command::new("ssh");
    command.arg("-T").arg("-o").arg("BatchMode=yes");
    command.args(ssh_control_args());
    if let Some(port) = port {
        command.arg("-p").arg(port);
    }
    command
        .arg(target)
        .arg(format!(
            "hyp=$(command -v hyperlattice 2>/dev/null || printf '%s' \"$HOME/.local/bin/hyperlattice\"); \"$hyp\" mux server start --host {host} --port {listen_port} >/dev/null 2>&1"
        ))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDeliveryError {
    Unacknowledged,
    Rejected,
}

impl std::fmt::Display for InputDeliveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Unacknowledged => "mux input was sent but not acknowledged",
            Self::Rejected => "mux server rejected the input",
        })
    }
}

impl std::error::Error for InputDeliveryError {}

#[derive(Debug)]
enum SshDiscoveryError {
    Unavailable,
    Invalid,
}

impl std::fmt::Display for SshDiscoveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str(
                "remote hyperlattice mux server is not running or hyperlattice is unavailable",
            ),
            Self::Invalid => {
                formatter.write_str("remote mux connection info did not include a token")
            }
        }
    }
}

impl std::error::Error for SshDiscoveryError {}

fn connection_info_token(output: &[u8]) -> Option<String> {
    let start = output.iter().position(|byte| *byte == b'{')?;
    let end = output.iter().rposition(|byte| *byte == b'}')?;
    let info: serde_json::Value = serde_json::from_slice(output.get(start..=end)?).ok()?;
    info.get("token")
        .and_then(|value| value.as_str())
        .map(str::to_owned)
}

async fn discover_ssh_token(endpoint: &str) -> std::result::Result<String, SshDiscoveryError> {
    let (target, port, _) = parse_ssh_endpoint(endpoint).map_err(|_| SshDiscoveryError::Invalid)?;
    let mut command = tokio::process::Command::new("ssh");
    command.arg("-T").arg("-o").arg("BatchMode=yes");
    command.args(ssh_control_args());
    if let Some(port) = port {
        command.arg("-p").arg(port);
    }
    command
        .arg(target)
        .arg(
            "hyp=$(command -v hyperlattice 2>/dev/null || printf '%s' \"$HOME/.local/bin/hyperlattice\"); \"$hyp\" mux server connect-info --json",
        )
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let output = tokio::time::timeout(std::time::Duration::from_secs(10), command.output())
        .await
        .map_err(|_| SshDiscoveryError::Unavailable)?
        .map_err(|_| SshDiscoveryError::Unavailable)?;
    if !output.status.success() {
        return Err(SshDiscoveryError::Unavailable);
    }
    connection_info_token(&output.stdout).ok_or(SshDiscoveryError::Invalid)
}

fn ssh_control_args() -> Vec<String> {
    let Some(root) = ssh_state_root() else {
        return Vec::new();
    };
    vec![
        "-o".into(),
        "ControlMaster=auto".into(),
        "-o".into(),
        format!("ControlPersist={SSH_CONTROL_PERSIST_SECONDS}"),
        "-o".into(),
        format!("ControlPath={}", root.join("%C").display()),
    ]
}

fn ssh_forward_socket(endpoint: &str) -> Option<PathBuf> {
    use std::hash::{Hash as _, Hasher as _};

    let mut hash = std::collections::hash_map::DefaultHasher::new();
    endpoint.hash(&mut hash);
    Some(ssh_state_root()?.join(format!("forward-{:016x}", hash.finish())))
}

#[cfg(unix)]
async fn ssh_forward_ready(socket: &Path) -> bool {
    tokio::time::timeout(
        std::time::Duration::from_millis(100),
        tokio::net::UnixStream::connect(socket),
    )
    .await
    .is_ok_and(|result| result.is_ok())
}

#[cfg(not(unix))]
async fn ssh_forward_ready(_socket: &Path) -> bool {
    false
}

async fn request_ssh_forward(
    target: &str,
    ssh_port: Option<&str>,
    remote: &str,
    socket: &Path,
) -> bool {
    let mut command = tokio::process::Command::new("ssh");
    command
        .arg("-T")
        .arg("-o")
        .arg("BatchMode=yes")
        .args(ssh_control_args())
        .arg("-O")
        .arg("forward")
        .arg("-L")
        .arg(format!("{}:{remote}", socket.display()));
    if let Some(ssh_port) = ssh_port {
        command.arg("-p").arg(ssh_port);
    }
    command
        .arg(target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(5), command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

async fn ensure_ssh_control_master(target: &str, ssh_port: Option<&str>) -> bool {
    let mut command = tokio::process::Command::new("ssh");
    command
        .arg("-T")
        .arg("-o")
        .arg("BatchMode=yes")
        .args(ssh_control_args());
    if let Some(ssh_port) = ssh_port {
        command.arg("-p").arg(ssh_port);
    }
    command
        .arg(target)
        .arg("true")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(10), command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

async fn ensure_ssh_forward(endpoint: &str, cached_socket: Option<&Path>) -> Option<PathBuf> {
    let (target, ssh_port, remote) = parse_ssh_endpoint(endpoint).ok()?;
    let remote = canonicalize_loopback_remote(remote);
    if let Some(socket) = cached_socket
        && ssh_forward_ready(socket).await
    {
        return Some(socket.to_path_buf());
    }
    let socket = ssh_forward_socket(endpoint)?;
    if !request_ssh_forward(&target, ssh_port.as_deref(), &remote, &socket).await {
        if !ensure_ssh_control_master(&target, ssh_port.as_deref()).await {
            return None;
        }
        let _ = std::fs::remove_file(&socket);
        if !request_ssh_forward(&target, ssh_port.as_deref(), &remote, &socket).await {
            let _ = std::fs::remove_file(&socket);
            if !request_ssh_forward(&target, ssh_port.as_deref(), &remote, &socket).await {
                return None;
            }
        }
    }
    for _ in 0..20 {
        if ssh_forward_ready(&socket).await {
            return Some(socket);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    None
}

fn ssh_proxy_listen(remote: String) -> Option<(std::net::IpAddr, u16)> {
    let remote = canonicalize_loopback_remote(remote);
    let (host, port) = remote.rsplit_once(':')?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    Some((host.parse().ok()?, port.parse().ok()?))
}

fn parse_ssh_proxy_token(line: &[u8]) -> Option<String> {
    let token = std::str::from_utf8(line)
        .ok()?
        .strip_prefix("HL_MUX_TOKEN ")?
        .trim_end_matches('\r');
    (!token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'))
    .then(|| token.to_owned())
}

async fn read_ssh_proxy_token(reader: &mut (impl AsyncRead + Unpin)) -> Result<String> {
    let mut line = Vec::with_capacity(64);
    loop {
        let byte = reader.read_u8().await?;
        if byte == b'\n' {
            break;
        }
        line.push(byte);
        if line.len() > 256 {
            bail!("ssh mux proxy token line is too long");
        }
    }
    parse_ssh_proxy_token(&line).ok_or_else(|| eyre!("ssh mux proxy did not return a token"))
}

async fn open_ssh_proxy_transport(endpoint: &str) -> Result<(Transport, String)> {
    let (target, port, remote) = parse_ssh_endpoint(endpoint)?;
    let Some((host, listen_port)) = ssh_proxy_listen(remote) else {
        bail!("ssh mux proxy requires a numeric remote listen address");
    };
    let mut command = tokio::process::Command::new("ssh");
    command
        .arg("-T")
        .arg("-o")
        .arg("BatchMode=yes")
        .args(ssh_control_args());
    if let Some(port) = port {
        command.arg("-p").arg(port);
    }
    command
        .arg(target)
        .arg(format!(
            "hyp=$(command -v hyperlattice 2>/dev/null || printf '%s' \"$HOME/.local/bin/hyperlattice\"); \"$hyp\" mux server stdio-proxy --host {host} --port {listen_port}"
        ))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| eyre!("ssh stdout was not piped"))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| eyre!("ssh stdin was not piped"))?;
    let token = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        read_ssh_proxy_token(&mut stdout),
    )
    .await??;
    Ok((
        Transport {
            reader: Box::new(stdout),
            writer: Box::new(stdin),
            _child: Some(child),
        },
        token,
    ))
}

async fn open_transport(endpoint: &str) -> Result<Transport> {
    if endpoint.starts_with("ssh://") {
        let (target, port, remote) = parse_ssh_endpoint(endpoint)?;
        let remote = canonicalize_loopback_remote(remote);
        let mut command = tokio::process::Command::new("ssh");
        command
            .arg("-T")
            .arg("-o")
            .arg("BatchMode=yes")
            .args(ssh_control_args())
            .arg("-W")
            .arg(remote);
        if let Some(port) = port {
            command.arg("-p").arg(port);
        }
        command
            .arg(target)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| eyre!("ssh stdout was not piped"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| eyre!("ssh stdin was not piped"))?;
        return Ok(Transport {
            reader: Box::new(stdout),
            writer: Box::new(stdin),
            _child: Some(child),
        });
    }
    let stream = connect_stream(endpoint).await?;
    stream.set_nodelay(true)?;
    let (reader, writer) = tokio::io::split(stream);
    Ok(Transport {
        reader: Box::new(reader),
        writer: Box::new(writer),
        _child: None,
    })
}

pub async fn ensure_server(root: &Path) -> Result<()> {
    if read_server_file(root).is_some() {
        let file = read_server_file(root).unwrap();
        if MuxClient::connect(&file.endpoint, &file.token)
            .await
            .is_ok()
        {
            return Ok(());
        }
    }
    start_detached(root).await?;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        if let Some(file) = read_server_file(root)
            && MuxClient::connect(&file.endpoint, &file.token)
                .await
                .is_ok()
        {
            return Ok(());
        }
    }
    bail!("mux server did not start")
}

#[cfg(test)]
mod tests {
    use super::{
        OutputChunk, OutputHub, connection_info_token, parse_ssh_endpoint, parse_ssh_proxy_token,
        ssh_proxy_listen,
    };

    #[tokio::test]
    async fn only_live_waiters_retain_mux_replies() {
        use super::{MuxClient, Transport};
        use crate::{model::PaneId, wire};
        use std::time::Duration;

        let (client, mut server) = tokio::io::duplex(8192);
        let (reader, writer) = tokio::io::split(client);
        let hello = wire::Frame::json(
            wire::FRAME_HELLO_OK,
            &wire::HelloOk {
                protocol: crate::model::PROTOCOL_VERSION,
                server: "test".into(),
                capabilities: vec![wire::CAPABILITY_INPUT_V2.into()],
            },
        )
        .unwrap();
        wire::write_frame(&mut server, &hello).await.unwrap();
        let client = MuxClient::connect_transport(
            Transport {
                reader: Box::new(reader),
                writer: Box::new(writer),
                _child: None,
            },
            "test",
        )
        .await
        .unwrap();
        let next = async |server: &mut tokio::io::DuplexStream| {
            wire::read_frame(server).await.unwrap().unwrap()
        };
        assert_eq!(next(&mut server).await.kind, wire::FRAME_HELLO);
        let pane = PaneId::new();
        client.input(&pane, b"x").await.unwrap();
        let input = next(&mut server).await;
        assert_eq!(wire::decode_input_v2(&input.payload).unwrap().2, b"x"[..]);
        assert!(client.pending_inputs.lock().unwrap().is_empty());

        tokio::select! {
            result = client.request(wire::Request::Ping) => panic!("unexpected {result:?}"),
            request = next(&mut server) => assert_eq!(request.kind, wire::FRAME_REQUEST),
        }
        assert!(client.pending.lock().unwrap().is_empty());

        let error = client
            .input_reliable(&pane, b"timeout", Duration::from_millis(10))
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<super::InputDeliveryError>(),
            Some(&super::InputDeliveryError::Unacknowledged)
        );
        let expired = next(&mut server).await;
        let (_, expired_seq, _) = wire::decode_input_v2(&expired.payload).unwrap();
        assert!(client.pending_inputs.lock().unwrap().is_empty());

        let reliable = client.input_reliable(&pane, b"y", Duration::from_secs(2));
        let ack = async {
            let frame = next(&mut server).await;
            let (_, sequence, bytes) = wire::decode_input_v2(&frame.payload).unwrap();
            assert_eq!(bytes, b"y"[..]);
            // A late rejection for the expired input must not reject this send.
            wire::write_frame(
                &mut server,
                &wire::Frame {
                    kind: wire::FRAME_INPUT_NACK,
                    payload: wire::encode_input_ack(expired_seq),
                },
            )
            .await
            .unwrap();
            wire::write_frame(
                &mut server,
                &wire::Frame {
                    kind: wire::FRAME_INPUT_ACK,
                    payload: wire::encode_input_ack(sequence),
                },
            )
            .await
            .unwrap();
        };
        let (result, ()) = tokio::join!(reliable, ack);
        result.unwrap();
        assert!(client.pending_inputs.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn output_subscriptions_filter_by_pane() {
        let hub = OutputHub::new();
        let mut first = hub.subscribe();
        let mut second = hub.subscribe();
        first.set_pane("pane:a");
        second.set_pane("pane:b");

        hub.send(OutputChunk::raw(
            "pane:a",
            bytes::Bytes::from_static(b"a"),
            8,
            false,
            Some(1),
        ))
        .await;
        assert!(first.try_recv().is_ok());
        assert!(second.try_recv().is_err());

        hub.send(OutputChunk::raw(
            "pane:b",
            bytes::Bytes::from_static(b"b"),
            8,
            false,
            Some(1),
        ))
        .await;
        assert!(second.try_recv().is_ok());
        assert!(first.try_recv().is_err());
    }

    #[test]
    fn parses_ssh_proxy_token_lines() {
        let token = "01234567-89ab-cdef-0123-456789abcdef";
        assert_eq!(
            parse_ssh_proxy_token(format!("HL_MUX_TOKEN {token}\r").as_bytes()),
            Some(token.to_owned())
        );
        assert_eq!(parse_ssh_proxy_token(b"garbage"), None);
        assert_eq!(parse_ssh_proxy_token(b"HL_MUX_TOKEN bad token"), None);
    }

    #[test]
    fn parses_numeric_ssh_proxy_listen_addresses() {
        assert_eq!(
            ssh_proxy_listen("localhost:7411".into()),
            Some((std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 7411))
        );
        assert_eq!(ssh_proxy_listen("example:7411".into()), None);
    }

    #[test]
    fn parses_ssh_mux_endpoints() {
        assert_eq!(
            parse_ssh_endpoint("ssh://builder@example.com/10.0.0.2:7411").unwrap(),
            ("builder@example.com".into(), None, "10.0.0.2:7411".into())
        );
        assert_eq!(
            parse_ssh_endpoint("ssh://builder@example.com:2222/127.0.0.1:9000").unwrap(),
            (
                "builder@example.com".into(),
                Some("2222".into()),
                "127.0.0.1:9000".into()
            )
        );
        assert_eq!(
            parse_ssh_endpoint("ssh://example.com").unwrap(),
            ("example.com".into(), None, "127.0.0.1:7411".into())
        );
        assert_eq!(
            parse_ssh_endpoint("ssh://builder@[2001:db8::10]:2222/127.0.0.1:9000").unwrap(),
            (
                "builder@2001:db8::10".into(),
                Some("2222".into()),
                "127.0.0.1:9000".into()
            )
        );
        assert_eq!(
            parse_ssh_endpoint("ssh://[2001:db8::10]").unwrap(),
            ("2001:db8::10".into(), None, "127.0.0.1:7411".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("private.json");
        super::write_private_file(&path, b"secret").unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn connection_info_tolerates_login_banner_noise() {
        let output = b"welcome banner\n{\n  \"token\": \"secret\"\n}\ntrailing noise\n";
        assert_eq!(connection_info_token(output).as_deref(), Some("secret"));
    }
}

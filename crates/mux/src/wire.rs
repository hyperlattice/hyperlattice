use crate::model::{
    CaptureFormat, CommandSpec, Event, LayoutPreset, PaneActivityInfo, PaneId, PaneInfo, SessionId,
    SessionInfo, SessionInspection, SplitDirection, WindowId, WindowInfo, WindowLayoutPreset,
};
use base64::Engine as _;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const FRAME_HELLO: u8 = 1;
pub const FRAME_HELLO_OK: u8 = 2;
pub const FRAME_REQUEST: u8 = 3;
pub const FRAME_RESPONSE: u8 = 4;
pub const FRAME_INPUT: u8 = 5;
pub const FRAME_SNAPSHOT: u8 = 7;
pub const FRAME_EVENT: u8 = 8;
pub const FRAME_DETACH: u8 = 9;
pub const FRAME_OUTPUT: u8 = 10;
pub const FRAME_SNAPSHOT_LZ4: u8 = 11;
pub const FRAME_SNAPSHOT_DELTA: u8 = 12;
pub const FRAME_SNAPSHOT_DELTA_LZ4: u8 = 13;
pub const FRAME_SNAPSHOT_ZSTD: u8 = 14;
pub const FRAME_SNAPSHOT_DELTA_ZSTD: u8 = 15;
pub const FRAME_STREAM_RESPONSE: u8 = 16;

pub const CAPABILITY_SNAPSHOT_LZ4: &str = "snapshot-lz4";
pub const CAPABILITY_SNAPSHOT_ZSTD: &str = "snapshot-zstd";
pub const CAPABILITY_SNAPSHOT_DELTA: &str = "snapshot-delta";
pub const CAPABILITY_CAPTURE_ZSTD: &str = "capture-zstd";

pub const MAX_FRAME: usize = 96 * 1024 * 1024;
pub const MAX_CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;
pub const ZSTD_WINDOW_LOG: u32 = 14;

pub fn decode_zstd_frame_with(
    decompressor: &mut zstd::bulk::Decompressor<'_>,
    encoded: &[u8],
    max_decoded: usize,
) -> Option<Vec<u8>> {
    if let Ok(Some(size)) = zstd::zstd_safe::get_frame_content_size(encoded) {
        if size > max_decoded as u64 {
            return None;
        }
        return decompressor.decompress(encoded, size as usize).ok();
    }

    use std::io::Read as _;
    let decoder = zstd::stream::read::Decoder::new(encoded).ok()?;
    let mut limited = decoder.take((max_decoded as u64).saturating_add(1));
    let mut decoded = Vec::new();
    limited.read_to_end(&mut decoded).ok()?;
    if decoded.len() > max_decoded {
        return None;
    }
    decoded.shrink_to_fit();
    Some(decoded)
}

pub fn decode_zstd_frame(encoded: &[u8], max_decoded: usize) -> Option<Vec<u8>> {
    decode_zstd_frame_with(
        &mut zstd::bulk::Decompressor::new().ok()?,
        encoded,
        max_decoded,
    )
}

pub const fn clipboard_encoded_len(decoded: usize) -> usize {
    decoded.div_ceil(3) * 4
}

pub fn clipboard_decoded_len(encoded: &str) -> Option<usize> {
    if !encoded.len().is_multiple_of(4) {
        return None;
    }
    let padding = if encoded.ends_with("==") {
        2
    } else if encoded.ends_with('=') {
        1
    } else {
        0
    };
    Some(encoded.len() / 4 * 3 - padding)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    pub token: String,
    pub protocol: u16,
    pub client: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelloOk {
    pub protocol: u16,
    pub server: String,
    #[serde(default)]
    pub node: Option<NodeInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub request_id: u64,
    pub op: Request,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub request_id: u64,
    pub response: Option<Response>,
    pub error: Option<String>,
}

impl ResponseEnvelope {
    pub fn ok(request_id: u64, response: Response) -> Self {
        Self {
            request_id,
            response: Some(response),
            error: None,
        }
    }

    pub fn error(request_id: u64, error: impl Into<String>) -> Self {
        Self {
            request_id,
            response: None,
            error: Some(error.into()),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Request {
    Ping,
    ServerStatus,
    ServerStop,
    NewSession {
        label: Option<String>,
        window_label: Option<String>,
        spawn: SpawnRequest,
    },
    ListSessions,
    ListSessionsConditional {
        since_revision: u64,
    },
    InspectSession {
        target: String,
        #[serde(default)]
        since_revision: Option<u64>,
    },
    KillSessions {
        targets: Vec<String>,
    },
    CreatePane {
        session: Option<String>,
        window: Option<String>,
        anchor: Option<String>,
        direction: Option<SplitDirection>,
        ratio: u8,
        new_window: bool,
        focus: bool,
        spawn: SpawnRequest,
    },
    ListWindows {
        session: Option<String>,
        #[serde(default)]
        since_revision: Option<u64>,
    },
    ListPanes {
        session: Option<String>,
        #[serde(default)]
        since_revision: Option<u64>,
    },
    InspectPane {
        target: String,
        session: Option<String>,
        #[serde(default)]
        since_revision: Option<u64>,
    },
    ListPaneActivities {
        session: Option<String>,
    },
    PaneCwd {
        pane: Option<String>,
        session: Option<String>,
    },
    ClosePanes {
        targets: Vec<String>,
        session: Option<String>,
    },
    MovePane {
        pane: String,
        session: Option<String>,
        window: Option<String>,
        direction: Option<SplitDirection>,
        ratio: u8,
        new_window: bool,
        focus: bool,
    },
    CloseWindow {
        target: String,
        session: Option<String>,
    },
    SetWindowLayout {
        target: Option<String>,
        session: Option<String>,
        layout: WindowLayoutPreset,
        main_ratio: u8,
    },
    MoveWindow {
        target: String,
        session: Option<String>,
        position: usize,
    },
    SetPaneInputLock {
        pane: Option<String>,
        session: Option<String>,
        locked: bool,
    },
    Input {
        pane: String,
        session: Option<String>,
        data_base64: String,
    },
    Capture {
        pane: Option<String>,
        session: Option<String>,
        window: Option<String>,
        format: CaptureFormat,
        trim: bool,
        unwrap: bool,
        #[serde(default)]
        since_revision: Option<String>,
        #[serde(default)]
        lines: Option<usize>,
    },
    SwapPanes {
        first: String,
        second: String,
    },
    ResizePane {
        pane: String,
        session: Option<String>,
        rows: u16,
        cols: u16,
    },
    ResizeSplit {
        pane: String,
        session: Option<String>,
        ratio: u8,
    },
    Focus {
        session: Option<String>,
        target: String,
    },
    Zoom {
        session: Option<String>,
        pane: Option<String>,
        on: Option<bool>,
    },
    ApplyLayout {
        session: Option<String>,
        window: Option<String>,
        preset: LayoutPreset,
    },
    Attach {
        session: String,
        rows: u16,
        cols: u16,
    },
    AttachResize {
        session: String,
        rows: u16,
        cols: u16,
    },
    Wait {
        target: String,
        session: Option<String>,
        timeout_ms: Option<u64>,
    },
    Rename {
        target: String,
        session: Option<String>,
        kind: Option<String>,
        label: Option<String>,
    },
    SubscribeEvents {
        session: Option<String>,
        #[serde(default)]
        pane: Option<String>,
        #[serde(default)]
        window: Option<String>,
        all: bool,
        kinds: Vec<String>,
    },
    StreamPane {
        pane: String,
        session: Option<String>,
        #[serde(default)]
        after: Option<u64>,
    },
    SetClipboard {
        selection: String,
        data_base64: String,
    },
    GetClipboard {
        selection: Option<String>,
        #[serde(default)]
        since_revision: Option<u64>,
    },
    ClearClipboard,
    AutomationAdd {
        name: String,
        event: String,
        session: Option<String>,
        once: bool,
        command: Vec<String>,
    },
    AutomationList,
    AutomationListConditional {
        since_revision: u64,
    },
    AutomationRemove {
        targets: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub keep_open: bool,
    #[serde(default)]
    pub resume: bool,
    pub shell: Option<String>,
    pub shell_none: bool,
    pub interactive: bool,
    pub env: Vec<String>,
    pub label: Option<String>,
    #[serde(default)]
    pub scrollback: Option<usize>,
    #[serde(default)]
    pub rows: Option<u16>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub stream_output: bool,
}

impl SpawnRequest {
    pub fn command_spec(&self) -> CommandSpec {
        CommandSpec {
            argv: self.argv.clone(),
            shell: self.shell.clone(),
            shell_none: self.shell_none,
            interactive: self.interactive,
            env: self.env.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreatedSession {
    pub session_id: SessionId,
    pub window_id: WindowId,
    pub pane_ids: Vec<PaneId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreatedPane {
    pub session_id: SessionId,
    pub window_id: WindowId,
    pub pane_ids: Vec<PaneId>,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaptureResult {
    pub pane: PaneId,
    pub bytes_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    pub status: crate::model::PaneStatus,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub unchanged: bool,
}

fn decode_bytes_base64(encoded: &str, encoding: Option<&str>) -> Option<Vec<u8>> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    match encoding {
        None | Some("identity") => Some(bytes),
        Some("lz4") => {
            let (size, _) = lz4_flex::block::uncompressed_size(&bytes).ok()?;
            if size > MAX_FRAME {
                return None;
            }
            lz4_flex::block::decompress_size_prepended(&bytes).ok()
        }
        Some("zstd") => decode_zstd_frame(&bytes, MAX_FRAME),
        _ => None,
    }
}

impl CaptureResult {
    pub fn decode_bytes(&self) -> Option<Vec<u8>> {
        decode_bytes_base64(&self.bytes_base64, self.encoding.as_deref())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipboardContents {
    pub selection: String,
    pub bytes_base64: String,
    pub byte_len: usize,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipboardResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub contents: Option<ClipboardContents>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AutomationInfo {
    pub id: String,
    pub name: String,
    pub event: String,
    pub session: Option<String>,
    pub once: bool,
    pub command: Vec<String>,
    pub runs: u64,
    pub last_exit_status: Option<i32>,
    pub last_error: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneInspectionResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub pane: Option<PaneInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AutomationListResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub automations: Vec<AutomationInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneCwdResult {
    pub pane: PaneId,
    pub cwd: String,
    pub pid: Option<u32>,
    pub live: bool,
}

fn serialize_u64_token<S>(value: &u64, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.collect_str(value)
}

fn deserialize_u64_token<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Token {
        Number(u64),
        String(String),
    }

    match Token::deserialize(deserializer)? {
        Token::Number(value) => Ok(value),
        Token::String(value) => value
            .parse()
            .map_err(|_| serde::de::Error::custom("invalid unsigned revision token")),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowListResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub windows: Vec<WindowInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionInspectionResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub inspection: Option<SessionInspection>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionListResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub sessions: Vec<SessionInfo>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PaneListResult {
    #[serde(
        serialize_with = "serialize_u64_token",
        deserialize_with = "deserialize_u64_token"
    )]
    pub revision: u64,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub panes: Vec<PaneInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerStatus {
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub node: Option<NodeInfo>,
    pub pid: u32,
    pub endpoint: String,
    pub sessions: usize,
    pub panes: usize,
    pub memory_bytes: Option<u64>,
    pub started: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachAccept {
    pub session: SessionId,
    pub window: Option<WindowId>,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WaitResult {
    pub target: String,
    pub kind: String,
    pub exit_status: Option<i32>,
    pub timed_out: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenameResult {
    pub target: String,
    pub kind: String,
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StreamPaneResult {
    pub pane: PaneId,
    pub bytes_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    pub status: crate::model::PaneStatus,
    pub end: u64,
    pub available_from: u64,
    pub resumed: bool,
    #[serde(skip)]
    pub(crate) bytes: Option<Bytes>,
}

impl StreamPaneResult {
    pub fn encoded_payload_len(&self) -> usize {
        if self.bytes_base64.is_empty() {
            self.bytes.as_ref().map_or(0, |bytes| bytes.len())
        } else {
            self.bytes_base64.len()
        }
    }

    pub fn decode_bytes_shared(&self) -> Option<Bytes> {
        if let Some(bytes) = &self.bytes {
            return match self.encoding.as_deref() {
                None | Some("identity") => Some(bytes.clone()),
                Some("zstd") => decode_zstd_frame(bytes, MAX_FRAME).map(Bytes::from),
                Some("lz4") => {
                    let (size, _) = lz4_flex::block::uncompressed_size(bytes).ok()?;
                    if size > MAX_FRAME {
                        return None;
                    }
                    lz4_flex::block::decompress_size_prepended(bytes)
                        .ok()
                        .map(Bytes::from)
                }
                _ => None,
            };
        }
        decode_bytes_base64(&self.bytes_base64, self.encoding.as_deref()).map(Bytes::from)
    }

    pub fn decode_bytes(&self) -> Option<Vec<u8>> {
        self.decode_bytes_shared().map(|bytes| bytes.to_vec())
    }
}

const STREAM_ENCODING_IDENTITY: u8 = 0;
const STREAM_ENCODING_ZSTD: u8 = 1;
const STREAM_ENCODING_LZ4: u8 = 2;
const STREAM_RESPONSE_FIXED_LEN: usize = 8 + 2 + 1 + 4 + 8 + 8 + 1 + 1 + 4;

pub fn encode_stream_response(
    request_id: u64,
    result: &StreamPaneResult,
    parts: &[Bytes],
) -> Option<Frame> {
    let pane = result.pane.as_str().as_bytes();
    let pane_len = u16::try_from(pane.len()).ok()?;
    let payload_len = u32::try_from(parts.iter().map(|part| part.len()).sum::<usize>()).ok()?;
    let encoding = match result.encoding.as_deref() {
        None | Some("identity") => STREAM_ENCODING_IDENTITY,
        Some("zstd") => STREAM_ENCODING_ZSTD,
        Some("lz4") => STREAM_ENCODING_LZ4,
        _ => return None,
    };
    let (status, exit_code) = match result.status {
        crate::model::PaneStatus::Running => (0_u8, 0_i32),
        crate::model::PaneStatus::Closed => (1_u8, 0_i32),
        crate::model::PaneStatus::Exited(code) => (2_u8, code),
    };
    let payload_len_usize = payload_len as usize;
    let mut bytes = Vec::with_capacity(STREAM_RESPONSE_FIXED_LEN + pane.len() + payload_len_usize);
    bytes.extend_from_slice(&request_id.to_le_bytes());
    bytes.extend_from_slice(&pane_len.to_le_bytes());
    bytes.push(status);
    bytes.extend_from_slice(&exit_code.to_le_bytes());
    bytes.extend_from_slice(&result.end.to_le_bytes());
    bytes.extend_from_slice(&result.available_from.to_le_bytes());
    bytes.push(u8::from(result.resumed));
    bytes.push(encoding);
    bytes.extend_from_slice(&payload_len.to_le_bytes());
    bytes.extend_from_slice(pane);
    for part in parts {
        bytes.extend_from_slice(part);
    }
    Some(Frame {
        kind: FRAME_STREAM_RESPONSE,
        payload: Bytes::from(bytes),
    })
}

pub fn decode_stream_response(payload: &Bytes) -> Option<(u64, StreamPaneResult)> {
    if payload.len() < STREAM_RESPONSE_FIXED_LEN {
        return None;
    }
    let request_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
    let pane_len = u16::from_le_bytes(payload[8..10].try_into().ok()?) as usize;
    let status = payload[10];
    let exit_code = i32::from_le_bytes(payload[11..15].try_into().ok()?);
    let end = u64::from_le_bytes(payload[15..23].try_into().ok()?);
    let available_from = u64::from_le_bytes(payload[23..31].try_into().ok()?);
    let resumed = payload[31] != 0;
    let encoding = match payload[32] {
        STREAM_ENCODING_IDENTITY => None,
        STREAM_ENCODING_ZSTD => Some("zstd".into()),
        STREAM_ENCODING_LZ4 => Some("lz4".into()),
        _ => return None,
    };
    let payload_len = u32::from_le_bytes(payload[33..37].try_into().ok()?) as usize;
    let data_start = STREAM_RESPONSE_FIXED_LEN + pane_len;
    let data_end = data_start.checked_add(payload_len)?;
    if payload.len() != data_end {
        return None;
    }
    let pane = std::str::from_utf8(&payload[STREAM_RESPONSE_FIXED_LEN..data_start]).ok()?;
    let status = match status {
        0 => crate::model::PaneStatus::Running,
        1 => crate::model::PaneStatus::Closed,
        2 => crate::model::PaneStatus::Exited(exit_code),
        _ => return None,
    };
    Some((
        request_id,
        StreamPaneResult {
            pane: pane.parse().ok()?,
            bytes_base64: String::new(),
            encoding,
            status,
            end,
            available_from,
            resumed,
            bytes: Some(payload.slice(data_start..data_end)),
        },
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Response {
    Pong,
    ServerStatus(ServerStatus),
    ServerStopped,
    CreatedSession(CreatedSession),
    Sessions(Vec<SessionInfo>),
    SessionList(SessionListResult),
    Session(SessionInspection),
    SessionInspection(SessionInspectionResult),
    CreatedPane(CreatedPane),
    Windows(Vec<WindowInfo>),
    WindowList(WindowListResult),
    Panes(Vec<PaneInfo>),
    PaneList(PaneListResult),
    Pane(PaneInfo),

    PaneInspection(PaneInspectionResult),
    PaneActivities(Vec<PaneActivityInfo>),
    PaneCwd(PaneCwdResult),
    Capture(CaptureResult),
    StreamPane(StreamPaneResult),
    Clipboard(ClipboardContents),
    ClipboardPoll(ClipboardResult),
    Attach(AttachAccept),
    Wait(WaitResult),
    Renamed(RenameResult),
    EventsSubscribed,
    Automation(AutomationInfo),
    Automations(Vec<AutomationInfo>),
    AutomationList(AutomationListResult),
    Done,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub kind: u8,
    pub payload: Bytes,
}

impl Frame {
    pub fn json(kind: u8, value: &impl Serialize) -> std::io::Result<Self> {
        let payload = serde_json::to_vec(value)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        Ok(Self {
            kind,
            payload: Bytes::from(payload),
        })
    }

    pub fn parse_json<'a, T: Deserialize<'a>>(&'a self) -> std::io::Result<T> {
        serde_json::from_slice(&self.payload)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    }
}

pub async fn write_frame<W>(writer: &mut W, frame: &Frame) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let len = u32::try_from(frame.payload.len() + 1)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    let mut header = [0_u8; 5];
    header[..4].copy_from_slice(&len.to_le_bytes());
    header[4] = frame.kind;
    if frame.payload.len() <= 8 * 1024 {
        let mut bytes = Vec::with_capacity(5 + frame.payload.len());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(&frame.payload);
        writer.write_all(&bytes).await?;
    } else {
        writer.write_all(&header).await?;
        writer.write_all(&frame.payload).await?;
    }
    writer.flush().await
}

pub async fn read_frame<R>(reader: &mut R) -> std::io::Result<Option<Frame>>
where
    R: AsyncRead + Unpin + ?Sized,
{
    read_frame_with_limit(reader, MAX_FRAME).await
}

pub async fn read_frame_with_limit<R>(
    reader: &mut R,
    max_frame: usize,
) -> std::io::Result<Option<Frame>>
where
    R: AsyncRead + Unpin + ?Sized,
{
    let mut len_buf = [0_u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > max_frame {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid frame length",
        ));
    }
    let kind = reader.read_u8().await?;
    let mut payload = vec![0_u8; len - 1];
    reader.read_exact(&mut payload).await?;
    Ok(Some(Frame {
        kind,
        payload: Bytes::from(payload),
    }))
}

pub fn encode_input(pane: &PaneId, bytes: &[u8]) -> Bytes {
    let id = pane.as_str().as_bytes();
    let mut out = Vec::with_capacity(2 + id.len() + bytes.len());
    out.extend_from_slice(&(id.len() as u16).to_le_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(bytes);
    Bytes::from(out)
}

pub fn decode_input(payload: &Bytes) -> Option<(&str, Bytes)> {
    if payload.len() < 2 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    if payload.len() < 2 + len {
        return None;
    }
    let id = std::str::from_utf8(&payload[2..2 + len]).ok()?;
    Some((id, payload.slice(2 + len..)))
}

pub fn output_payload_bytes_offset(pane: &PaneId) -> usize {
    2 + pane.as_str().len() + 8
}

pub fn encode_output_parts(pane: &PaneId, end: u64, parts: &[&[u8]]) -> Bytes {
    let id = pane.as_str().as_bytes();
    let bytes_len = parts.iter().map(|part| part.len()).sum::<usize>();
    let mut out = Vec::with_capacity(2 + id.len() + 8 + bytes_len);
    out.extend_from_slice(&(id.len() as u16).to_le_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(&end.to_le_bytes());
    for part in parts {
        out.extend_from_slice(part);
    }
    Bytes::from(out)
}

pub fn encode_output(pane: &PaneId, end: u64, bytes: &[u8]) -> Bytes {
    let id = pane.as_str().as_bytes();
    let mut out = Vec::with_capacity(2 + id.len() + 8 + bytes.len());
    out.extend_from_slice(&(id.len() as u16).to_le_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(&end.to_le_bytes());
    out.extend_from_slice(bytes);
    Bytes::from(out)
}

pub fn decode_output(payload: &Bytes) -> Option<(&str, u64, Bytes)> {
    if payload.len() < 2 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    if payload.len() < 2 + len + 8 {
        return None;
    }
    let id = std::str::from_utf8(&payload[2..2 + len]).ok()?;
    let end_at = 2 + len;
    let end = u64::from_le_bytes(payload[end_at..end_at + 8].try_into().ok()?);
    Some((id, end, payload.slice(end_at + 8..)))
}

pub fn encode_event(event: &Event) -> std::io::Result<Frame> {
    Frame::json(FRAME_EVENT, event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_stream_response_round_trips_metadata_and_shared_bytes() {
        let pane: PaneId = "pane:test".parse().unwrap();
        let result = StreamPaneResult {
            pane,
            bytes_base64: String::new(),
            encoding: None,
            status: crate::model::PaneStatus::Exited(7),
            end: 42,
            available_from: 3,
            resumed: true,
            bytes: None,
        };
        let frame =
            encode_stream_response(9, &result, &[Bytes::from_static(b"raw-output")]).unwrap();
        assert_eq!(frame.kind, FRAME_STREAM_RESPONSE);
        let (request_id, decoded) = decode_stream_response(&frame.payload).unwrap();
        assert_eq!(request_id, 9);
        assert_eq!(decoded.pane.as_str(), "pane:test");
        assert_eq!(decoded.status, crate::model::PaneStatus::Exited(7));
        assert_eq!(decoded.end, 42);
        assert_eq!(decoded.available_from, 3);
        assert!(decoded.resumed);
        assert_eq!(&decoded.decode_bytes_shared().unwrap()[..], b"raw-output");
        assert!(frame.payload.windows(10).any(|part| part == b"raw-output"));

        let compressed = lz4_flex::block::compress_prepend_size(b"raw-output");
        let result = StreamPaneResult {
            encoding: Some("lz4".into()),
            ..result
        };
        let frame = encode_stream_response(10, &result, &[Bytes::from(compressed)]).unwrap();
        let (request_id, decoded) = decode_stream_response(&frame.payload).unwrap();
        assert_eq!(request_id, 10);
        assert_eq!(decoded.encoding.as_deref(), Some("lz4"));
        assert_eq!(&decoded.decode_bytes_shared().unwrap()[..], b"raw-output");
    }

    #[test]
    fn pane_list_revisions_serialize_as_exact_strings() {
        let result = PaneListResult {
            revision: u64::MAX,
            unchanged: true,
            panes: Vec::new(),
        };
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(encoded.contains("\"revision\":\"18446744073709551615\""));
        let decoded: PaneListResult = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.revision, u64::MAX);

        let numeric: PaneListResult = serde_json::from_str(
            "{\"revision\":18446744073709551615,\"unchanged\":true,\"panes\":[]}",
        )
        .unwrap();
        assert_eq!(numeric.revision, u64::MAX);

        let changed_empty = serde_json::to_string(&PaneListResult {
            revision: 1,
            unchanged: false,
            panes: Vec::new(),
        })
        .unwrap();
        assert!(changed_empty.contains("\"panes\":[]"));
    }
}

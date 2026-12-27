use crate::model::{
    CaptureFormat, CommandSpec, Event, LayoutPreset, NodeInfo, PaneActivityInfo, PaneId, PaneInfo,
    SessionId, SessionInfo, SessionInspection, SplitDirection, WindowId, WindowInfo,
    WindowLayoutPreset,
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
pub const FRAME_OUTPUT_LZ4: u8 = 16;
pub const FRAME_OUTPUT_V2: u8 = 17;
pub const FRAME_OUTPUT_V2_LZ4: u8 = 18;
pub const FRAME_OUTPUT_V2_ZSTD: u8 = 19;
pub const FRAME_CAPTURE_BINARY: u8 = 20;
pub const FRAME_OUTPUT_V3: u8 = 21;
pub const FRAME_OUTPUT_V3_LZ4: u8 = 22;
pub const FRAME_OUTPUT_V3_ZSTD: u8 = 23;
pub const FRAME_INPUT_V2: u8 = 24;
pub const FRAME_INPUT_ACK: u8 = 25;
pub const FRAME_INPUT_V2_LZ4: u8 = 26;
pub const FRAME_EVENT_BATCH_ZSTD: u8 = 27;
pub const FRAME_INPUT_NACK: u8 = 28;
pub const FRAME_STREAM_RESPONSE: u8 = 29;
pub const FRAME_NODE_STATUS_RESPONSE: u8 = 30;
pub const FRAME_NODE_STATUS_REQUEST: u8 = 31;
pub const FRAME_NODE_STATUS_COMPACT_RESPONSE: u8 = 32;

pub const CAPABILITY_SNAPSHOT_LZ4: &str = "snapshot-lz4";
pub const CAPABILITY_SNAPSHOT_ZSTD: &str = "snapshot-zstd";
pub const CAPABILITY_SNAPSHOT_DELTA: &str = "snapshot-delta";
pub const CAPABILITY_CAPTURE_ZSTD: &str = "capture-zstd";
pub const CAPABILITY_CAPTURE_BINARY: &str = "capture-binary";
pub const CAPABILITY_OUTPUT_LZ4: &str = "output-lz4";
pub const CAPABILITY_OUTPUT_ZSTD: &str = "output-zstd";
pub const CAPABILITY_OUTPUT_V2: &str = "output-v2";
pub const CAPABILITY_OUTPUT_V3: &str = "output-v3";
pub const CAPABILITY_INPUT_V2: &str = "input-v2";
pub const CAPABILITY_INPUT_LZ4: &str = "input-lz4";
pub const CAPABILITY_EVENT_BATCH_ZSTD: &str = "event-batch-zstd";
pub const CAPABILITY_STREAM_RESUME: &str = "stream-resume-v1";
pub const CAPABILITY_STREAM_BINARY: &str = "stream-binary-v1";
pub const CAPABILITY_STREAM_METADATA: &str = "stream-metadata-v1";
pub const CAPABILITY_CONDITIONAL_SESSION_LISTS: &str = "conditional_session_lists";
pub const CAPABILITY_NODE_STATUS: &str = "node-status-v1";
pub const CAPABILITY_STATUS_BINARY: &str = "status-binary-v1";
pub const CAPABILITY_STATUS_COMPACT: &str = "status-compact-v1";
pub const CAPABILITY_STREAM_ATTACH: &str = "stream-attach-v1";
pub const CAPABILITY_STREAM_EXCLUSIVE: &str = "stream-exclusive-v1";
pub const CAPABILITY_TAILSCALE_AUTH: &str = "tailscale_auth";
pub const CAPABILITY_AGENTS: &str = "agents_v1";
pub const CAPABILITY_AGENT_DETECTION: &str = "agent_detection_v1";
pub const CAPABILITY_AGENTS_V2: &str = "agents_v2";

pub const MAX_FRAME: usize = 96 * 1024 * 1024;
pub const MAX_OUTPUT_V2_UNCOMPRESSED: usize = 1024 * 1024;
pub const MAX_CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_OUTPUT_ZSTD_BYTES: usize = 1024 * 1024;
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
    pub capabilities: Vec<String>,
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
    NodeStatus,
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
        #[serde(default)]
        since_seq: Option<u64>,
    },
    StreamPane {
        pane: String,
        session: Option<String>,
        #[serde(default)]
        rows: Option<u16>,
        #[serde(default)]
        cols: Option<u16>,
        #[serde(default)]
        compressed: bool,
        #[serde(default)]
        since_output_offset: Option<u64>,
        #[serde(default)]
        after: Option<u64>,
        #[serde(default)]
        require_unwatched: bool,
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
    GetSessionViewport {
        session: String,
    },
    SetSessionViewport {
        session: String,
        mode: SessionViewportMode,
    },
    Agent(crate::agents::AgentRequest),
}

/// Configuration for automatic viewport changes from attached clients.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum SessionViewportMode {
    FollowClient,
    Fixed { rows: u16, cols: u16 },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionViewport {
    pub rows: u16,
    pub cols: u16,
    pub fixed: bool,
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

#[derive(Clone, Debug, Deserialize)]
pub struct CaptureResult {
    pub pane: PaneId,
    pub bytes_base64: String,
    #[serde(default)]
    pub binary: bool,
    #[serde(skip)]
    pub binary_bytes: Option<Bytes>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    pub status: crate::model::PaneStatus,
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub unchanged: bool,
    #[serde(default)]
    pub output_offset: Option<u64>,
    #[serde(default)]
    pub output_delta: bool,
    #[serde(default)]
    pub available_from: Option<u64>,
    #[serde(default)]
    pub resumed: bool,
    #[serde(default)]
    pub scrollback_complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback_generation: Option<u64>,
}

impl Serialize for CaptureResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct as _;
        let encoded_binary;
        let bytes_base64 = if self.bytes_base64.is_empty()
            && let Some(bytes) = &self.binary_bytes
        {
            encoded_binary = base64::engine::general_purpose::STANDARD.encode(bytes);
            &encoded_binary
        } else {
            &self.bytes_base64
        };
        let field_count = 11
            + usize::from(self.encoding.is_some())
            + usize::from(self.scrollback_generation.is_some());
        let mut state = serializer.serialize_struct("CaptureResult", field_count)?;
        state.serialize_field("pane", &self.pane)?;
        state.serialize_field("bytes_base64", bytes_base64)?;
        state.serialize_field("binary", &self.binary)?;
        if let Some(encoding) = &self.encoding {
            state.serialize_field("encoding", encoding)?;
        }
        state.serialize_field("status", &self.status)?;
        state.serialize_field("revision", &self.revision)?;
        state.serialize_field("unchanged", &self.unchanged)?;
        state.serialize_field("output_offset", &self.output_offset)?;
        state.serialize_field("output_delta", &self.output_delta)?;
        state.serialize_field("available_from", &self.available_from)?;
        state.serialize_field("resumed", &self.resumed)?;
        state.serialize_field("scrollback_complete", &self.scrollback_complete)?;
        if let Some(scrollback_generation) = self.scrollback_generation {
            state.serialize_field("scrollback_generation", &scrollback_generation)?;
        }
        state.end()
    }
}

impl CaptureResult {
    pub fn transport_len(&self) -> usize {
        if self.binary {
            let payload_len = self.binary_bytes.as_ref().map_or(0, |bytes| bytes.len());
            if self.output_offset.is_some() && self.available_from.is_some() {
                return payload_len
                    + STREAM_RESPONSE_FIXED_LEN
                    + usize::from(self.scrollback_generation.is_some()) * 8
                    + self.pane.as_str().len()
                    + 5;
            }
            payload_len + 13
        } else {
            self.bytes_base64.len()
        }
    }

    pub fn decode_bytes_shared(&self) -> Option<Bytes> {
        let bytes = if let Some(bytes) = &self.binary_bytes {
            bytes.clone()
        } else {
            Bytes::from(
                base64::engine::general_purpose::STANDARD
                    .decode(&self.bytes_base64)
                    .ok()?,
            )
        };
        match self.encoding.as_deref() {
            None | Some("identity") => Some(bytes),
            Some("lz4") => {
                let (size, _) = lz4_flex::block::uncompressed_size(&bytes).ok()?;
                if size > MAX_FRAME {
                    return None;
                }
                lz4_flex::block::decompress_size_prepended(&bytes)
                    .ok()
                    .map(Bytes::from)
            }
            Some("zstd") => decode_zstd_frame(&bytes, MAX_FRAME).map(Bytes::from),
            _ => None,
        }
    }

    pub fn decode_bytes(&self) -> Option<Vec<u8>> {
        self.decode_bytes_shared().map(|bytes| bytes.to_vec())
    }
}

pub fn encode_capture_binary(request_id: u64, bytes: &[u8]) -> Bytes {
    let mut payload = Vec::with_capacity(8 + bytes.len());
    payload.extend_from_slice(&request_id.to_be_bytes());
    payload.extend_from_slice(bytes);
    Bytes::from(payload)
}

pub fn decode_capture_binary(payload: &Bytes) -> Option<(u64, Bytes)> {
    let request_id = u64::from_be_bytes(payload.get(..8)?.try_into().ok()?);
    Some((request_id, payload.slice(8..)))
}

const STREAM_ENCODING_IDENTITY: u8 = 0;
const STREAM_ENCODING_ZSTD: u8 = 1;
const STREAM_ENCODING_LZ4: u8 = 2;
const STREAM_RESPONSE_FIXED_LEN: usize = 8 + 2 + 1 + 4 + 8 + 8 + 1 + 1 + 4;

pub fn encode_stream_response(request_id: u64, result: &CaptureResult) -> Option<Frame> {
    encode_stream_response_with_metadata(request_id, result, false)
}

pub fn encode_stream_response_with_metadata(
    request_id: u64,
    result: &CaptureResult,
    include_metadata: bool,
) -> Option<Frame> {
    let pane = result.pane.as_str().as_bytes();
    let pane_len = u16::try_from(pane.len()).ok()?;
    let bytes = result.binary_bytes.as_ref()?;
    let payload_len = u32::try_from(bytes.len()).ok()?;
    let end = result.output_offset?;
    let available_from = result.available_from?;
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
    let metadata = if include_metadata {
        result.scrollback_generation
    } else {
        None
    };
    let metadata_len = usize::from(metadata.is_some()) * 8;
    let mut payload =
        Vec::with_capacity(STREAM_RESPONSE_FIXED_LEN + metadata_len + pane.len() + bytes.len());
    payload.extend_from_slice(&request_id.to_le_bytes());
    payload.extend_from_slice(&pane_len.to_le_bytes());
    payload.push(status);
    payload.extend_from_slice(&exit_code.to_le_bytes());
    payload.extend_from_slice(&end.to_le_bytes());
    payload.extend_from_slice(&available_from.to_le_bytes());
    payload.push(
        u8::from(result.resumed)
            | (u8::from(result.output_delta) << 1)
            | (u8::from(result.scrollback_complete) << 2)
            | (u8::from(metadata.is_some()) << 3),
    );
    payload.push(encoding);
    payload.extend_from_slice(&payload_len.to_le_bytes());
    if let Some(scrollback_generation) = metadata {
        payload.extend_from_slice(&scrollback_generation.to_le_bytes());
    }
    payload.extend_from_slice(pane);
    payload.extend_from_slice(bytes);
    Some(Frame {
        kind: FRAME_STREAM_RESPONSE,
        payload: Bytes::from(payload),
    })
}

pub fn decode_stream_response(payload: &Bytes) -> Option<(u64, CaptureResult)> {
    if payload.len() < STREAM_RESPONSE_FIXED_LEN {
        return None;
    }
    let request_id = u64::from_le_bytes(payload[0..8].try_into().ok()?);
    let pane_len = u16::from_le_bytes(payload[8..10].try_into().ok()?) as usize;
    let status = payload[10];
    let exit_code = i32::from_le_bytes(payload[11..15].try_into().ok()?);
    let end = u64::from_le_bytes(payload[15..23].try_into().ok()?);
    let available_from = u64::from_le_bytes(payload[23..31].try_into().ok()?);
    let resumed = payload[31] & 1 != 0;
    let output_delta = payload[31] & 2 != 0;
    let scrollback_complete = payload[31] & 4 != 0;
    let has_metadata = payload[31] & 8 != 0;
    let encoding = match payload[32] {
        STREAM_ENCODING_IDENTITY => None,
        STREAM_ENCODING_ZSTD => Some("zstd".into()),
        STREAM_ENCODING_LZ4 => Some("lz4".into()),
        _ => return None,
    };
    let payload_len = u32::from_le_bytes(payload[33..37].try_into().ok()?) as usize;
    let scrollback_generation = if has_metadata {
        if payload.len() < STREAM_RESPONSE_FIXED_LEN + 8 {
            return None;
        }
        Some(u64::from_le_bytes(payload[37..45].try_into().ok()?))
    } else {
        None
    };
    let pane_start = STREAM_RESPONSE_FIXED_LEN.checked_add(usize::from(has_metadata) * 8)?;
    let data_start = pane_start.checked_add(pane_len)?;
    let data_end = data_start.checked_add(payload_len)?;
    if payload.len() != data_end {
        return None;
    }
    let pane = std::str::from_utf8(&payload[pane_start..data_start]).ok()?;
    let status = match status {
        0 => crate::model::PaneStatus::Running,
        1 => crate::model::PaneStatus::Closed,
        2 => crate::model::PaneStatus::Exited(exit_code),
        _ => return None,
    };
    Some((
        request_id,
        CaptureResult {
            pane: pane.parse().ok()?,
            bytes_base64: String::new(),
            binary: true,
            binary_bytes: Some(payload.slice(data_start..data_end)),
            encoding,
            status,
            revision: format!("stream-binary:{end}"),
            unchanged: false,
            output_offset: Some(end),
            output_delta,
            available_from: Some(available_from),
            resumed,
            scrollback_complete,
            scrollback_generation,
        },
    ))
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventJournalStatus {
    pub oldest_sequence: u64,
    pub latest_sequence: u64,
    pub retained_events: usize,
    pub retained_bytes: usize,
    pub capacity_events: usize,
    pub capacity_bytes: usize,
    pub durable: bool,
    #[serde(default)]
    pub published_events: u64,
    #[serde(default)]
    pub evicted_events: u64,
    #[serde(default)]
    pub sync_requests: u64,
    #[serde(default)]
    pub sync_resets: u64,
    #[serde(default)]
    pub compactions: u64,
    #[serde(default)]
    pub durable_write_errors: u64,
    #[serde(default)]
    pub journal_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeStatus {
    #[serde(default)]
    pub node: Option<std::sync::Arc<crate::model::NodeInfo>>,
    pub endpoint: std::sync::Arc<str>,
    #[serde(default)]
    pub os: std::sync::Arc<str>,
    #[serde(default)]
    pub arch: std::sync::Arc<str>,
    pub sessions: usize,
    pub panes: usize,
    #[serde(default)]
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
}

pub(crate) struct NodeStatusRef<'a> {
    pub node: Option<&'a crate::model::NodeInfo>,
    pub endpoint: &'a str,
    pub os: &'a str,
    pub arch: &'a str,
    pub sessions: usize,
    pub panes: usize,
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
}

impl NodeStatus {
    pub(crate) fn as_ref(&self) -> NodeStatusRef<'_> {
        NodeStatusRef {
            node: self.node.as_deref(),
            endpoint: &self.endpoint,
            os: &self.os,
            arch: &self.arch,
            sessions: self.sessions,
            panes: self.panes,
            active_panes: self.active_panes,
            memory_bytes: self.memory_bytes,
        }
    }
}

impl From<ServerStatus> for NodeStatus {
    fn from(status: ServerStatus) -> Self {
        Self {
            node: status.node.map(std::sync::Arc::new),
            endpoint: status.endpoint.into(),
            os: status.os.into(),
            arch: status.arch.into(),
            sessions: status.sessions,
            panes: status.panes,
            active_panes: status.active_panes,
            memory_bytes: status.memory_bytes,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerStatus {
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub node: Option<crate::model::NodeInfo>,
    pub pid: u32,
    pub endpoint: String,
    #[serde(default)]
    pub os: String,
    #[serde(default)]
    pub arch: String,
    pub sessions: usize,
    pub panes: usize,
    #[serde(default)]
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
    #[serde(default)]
    pub resize_policy: Option<String>,
    pub started: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub event_journal: Option<EventJournalStatus>,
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
#[allow(clippy::large_enum_variant)]
pub enum Response {
    Pong,
    ServerStatus(ServerStatus),
    NodeStatus(NodeStatus),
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
    SessionViewport(SessionViewport),
    Agent(crate::agents::AgentResponse),
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub kind: u8,
    pub payload: Bytes,
}

impl Frame {
    pub fn json(kind: u8, value: &impl Serialize) -> std::io::Result<Self> {
        Self::json_impl(kind, value, false)
    }

    fn json_compact(kind: u8, value: &impl Serialize) -> std::io::Result<Self> {
        Self::json_impl(kind, value, true)
    }

    fn json_impl(kind: u8, value: &impl Serialize, compact: bool) -> std::io::Result<Self> {
        let mut payload = Vec::with_capacity(256);
        serde_json::to_writer(&mut payload, value)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        if compact {
            payload.shrink_to_fit();
        }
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

pub(crate) async fn write_two_parts<W>(
    writer: &mut W,
    header: &[u8],
    payload: &[u8],
) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut header_pos = 0usize;
    let mut payload_pos = 0usize;
    while header_pos < header.len() || payload_pos < payload.len() {
        let header_remaining = &header[header_pos..];
        let payload_remaining = &payload[payload_pos..];
        let mut parts = [std::io::IoSlice::new(&[]), std::io::IoSlice::new(&[])];
        let mut part_count = 0usize;
        if !header_remaining.is_empty() {
            parts[part_count] = std::io::IoSlice::new(header_remaining);
            part_count += 1;
        }
        if !payload_remaining.is_empty() {
            parts[part_count] = std::io::IoSlice::new(payload_remaining);
            part_count += 1;
        }
        let written = writer.write_vectored(&parts[..part_count]).await?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write mux frame",
            ));
        }
        let header_written = written.min(header_remaining.len());
        header_pos += header_written;
        payload_pos += written - header_written;
    }
    Ok(())
}

pub async fn write_frame<W>(writer: &mut W, frame: &Frame) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    write_frames(writer, std::slice::from_ref(frame)).await
}

pub async fn write_frames<W>(writer: &mut W, frames: &[Frame]) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin + ?Sized,
{
    for frame in frames {
        let len = u32::try_from(frame.payload.len() + 1).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large")
        })?;
        let mut header = [0_u8; 5];
        header[..4].copy_from_slice(&len.to_le_bytes());
        header[4] = frame.kind;
        write_two_parts(writer, &header, &frame.payload).await?;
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
    let received = reader.read(&mut len_buf).await?;
    if received == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut len_buf[received..]).await?;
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

pub fn encode_output(pane: &PaneId, bytes: &[u8]) -> Bytes {
    encode_input(pane, bytes)
}

pub fn decode_output(payload: &Bytes) -> Option<(&str, Bytes)> {
    decode_input(payload)
}

pub fn encode_output_seq(pane: &PaneId, offset: u64, bytes: &[u8]) -> Bytes {
    let id = pane.as_str().as_bytes();
    let mut out = Vec::with_capacity(10 + id.len() + bytes.len());
    out.extend_from_slice(&(id.len() as u16).to_le_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(bytes);
    Bytes::from(out)
}

pub fn decode_output_seq(payload: &Bytes) -> Option<(&str, u64, Bytes)> {
    if payload.len() < 10 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    if payload.len() < 10 + len {
        return None;
    }
    let id = std::str::from_utf8(&payload[2..2 + len]).ok()?;
    let offset_start = 2 + len;
    let offset = u64::from_le_bytes(payload[offset_start..offset_start + 8].try_into().ok()?);
    Some((id, offset, payload.slice(offset_start + 8..)))
}

pub fn output_stream_id(pane: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in pane.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn encode_output_stream(stream: u64, offset: u64, bytes: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(16 + bytes.len());
    out.extend_from_slice(&stream.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(bytes);
    Bytes::from(out)
}

pub fn encode_input_v2(stream: u64, sequence: u64, bytes: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(16 + bytes.len());
    out.extend_from_slice(&stream.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(bytes);
    Bytes::from(out)
}

pub fn decode_input_v2(payload: &Bytes) -> Option<(u64, u64, Bytes)> {
    if payload.len() < 16 {
        return None;
    }
    let stream = u64::from_le_bytes(payload[..8].try_into().ok()?);
    let sequence = u64::from_le_bytes(payload[8..16].try_into().ok()?);
    Some((stream, sequence, payload.slice(16..)))
}

pub fn encode_input_ack(sequence: u64) -> Bytes {
    Bytes::from(sequence.to_le_bytes().to_vec())
}

pub fn decode_input_ack(payload: &[u8]) -> Option<u64> {
    if payload.len() != 8 {
        return None;
    }
    Some(u64::from_le_bytes(payload.try_into().ok()?))
}

pub fn decode_output_stream(payload: &Bytes) -> Option<(u64, u64, Bytes)> {
    if payload.len() < 16 {
        return None;
    }
    let stream = u64::from_le_bytes(payload[..8].try_into().ok()?);
    let offset = u64::from_le_bytes(payload[8..16].try_into().ok()?);
    Some((stream, offset, payload.slice(16..)))
}

pub fn encode_event(event: &Event) -> std::io::Result<Frame> {
    Frame::json_compact(FRAME_EVENT, event)
}

const MAX_EVENT_BATCH_BYTES: usize = 32 * 1024 * 1024;
const MAX_EVENT_BATCH_FRAMES: usize = 1024;

pub fn encode_event_batch_zstd_with(
    compressor: &mut zstd::bulk::Compressor<'static>,
    frames: &[Frame],
) -> std::io::Result<Frame> {
    if frames.len() > MAX_EVENT_BATCH_FRAMES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "event batch too large",
        ));
    }
    let mut batch = Vec::with_capacity(
        4 + frames.len() * 4
            + frames
                .iter()
                .map(|frame| frame.payload.len())
                .sum::<usize>(),
    );
    batch.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    for frame in frames {
        if frame.kind != FRAME_EVENT {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "event batch contains a non-event frame",
            ));
        }
        let len = u32::try_from(frame.payload.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "event frame too large")
        })?;
        batch.extend_from_slice(&len.to_le_bytes());
        batch.extend_from_slice(&frame.payload);
    }
    if batch.len() > MAX_EVENT_BATCH_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "event batch too large",
        ));
    }
    let mut payload = compressor
        .compress(&batch)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    payload.shrink_to_fit();
    Ok(Frame {
        kind: FRAME_EVENT_BATCH_ZSTD,
        payload: Bytes::from(payload),
    })
}

pub fn encode_event_batch_zstd(frames: &[Frame]) -> std::io::Result<Frame> {
    let mut compressor = zstd::bulk::Compressor::new(1)?;
    encode_event_batch_zstd_with(&mut compressor, frames)
}

pub fn decode_event_batch_zstd(encoded: &[u8]) -> Option<Vec<Frame>> {
    decode_event_batch_zstd_with(&mut zstd::bulk::Decompressor::new().ok()?, encoded)
}

pub fn decode_event_batch_zstd_with(
    decompressor: &mut zstd::bulk::Decompressor<'_>,
    encoded: &[u8],
) -> Option<Vec<Frame>> {
    let decoded = decode_zstd_frame_with(decompressor, encoded, MAX_EVENT_BATCH_BYTES)?;
    let bytes = Bytes::from(decoded);
    let mut position = 0_usize;
    let count = read_u32(&bytes, &mut position)? as usize;
    if count > MAX_EVENT_BATCH_FRAMES {
        return None;
    }
    let mut frames = Vec::with_capacity(count);
    for _ in 0..count {
        let len = read_u32(&bytes, &mut position)? as usize;
        let end = position.checked_add(len)?;
        if end > bytes.len() {
            return None;
        }
        frames.push(Frame {
            kind: FRAME_EVENT,
            payload: bytes.slice(position..end),
        });
        position = end;
    }
    if position != bytes.len() {
        return None;
    }
    Some(frames)
}

fn read_u32(bytes: &[u8], position: &mut usize) -> Option<u32> {
    let end = position.checked_add(4)?;
    let bytes = bytes.get(*position..end)?;
    *position = end;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn push_status_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_status_u64(bytes: &mut Vec<u8>, value: u64) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_status_string(bytes: &mut Vec<u8>, value: &str) -> bool {
    let Ok(len) = u32::try_from(value.len()) else {
        return false;
    };
    push_status_u32(bytes, len);
    bytes.extend_from_slice(value.as_bytes());
    true
}

fn push_status_strings(bytes: &mut Vec<u8>, values: &[String]) -> bool {
    let Ok(count) = u32::try_from(values.len()) else {
        return false;
    };
    push_status_u32(bytes, count);
    values.iter().all(|value| push_status_string(bytes, value))
}

fn take_status<'a>(payload: &'a [u8], position: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = position.checked_add(len)?;
    let bytes = payload.get(*position..end)?;
    *position = end;
    Some(bytes)
}

fn take_status_u32(payload: &[u8], position: &mut usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        take_status(payload, position, 4)?.try_into().ok()?,
    ))
}

fn take_status_u64(payload: &[u8], position: &mut usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        take_status(payload, position, 8)?.try_into().ok()?,
    ))
}

fn take_status_string(payload: &[u8], position: &mut usize) -> Option<String> {
    let len = usize::try_from(take_status_u32(payload, position)?).ok()?;
    String::from_utf8(take_status(payload, position, len)?.to_vec()).ok()
}

fn take_status_strings(payload: &[u8], position: &mut usize) -> Option<Vec<String>> {
    let count = usize::try_from(take_status_u32(payload, position)?).ok()?;
    let mut values = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        values.push(take_status_string(payload, position)?);
    }
    Some(values)
}

fn push_optional_count(bytes: &mut Vec<u8>, value: Option<usize>) -> Option<()> {
    if let Some(value) = value {
        bytes.push(1);
        push_status_u64(bytes, u64::try_from(value).ok()?);
    } else {
        bytes.push(0);
    }
    Some(())
}

fn take_optional_count(payload: &[u8], position: &mut usize) -> Option<Option<usize>> {
    match *take_status(payload, position, 1)?.first()? {
        0 => Some(None),
        1 => usize::try_from(take_status_u64(payload, position)?)
            .ok()
            .map(Some),
        _ => None,
    }
}

pub fn encode_node_status_request(request_id: u64) -> Frame {
    encode_node_status_request_mode(request_id, false)
}

pub(crate) fn encode_node_status_request_mode(request_id: u64, compact: bool) -> Frame {
    let mut payload = Vec::with_capacity(if compact { 9 } else { 8 });
    payload.extend_from_slice(&request_id.to_le_bytes());
    if compact {
        payload.push(1);
    }
    Frame {
        kind: FRAME_NODE_STATUS_REQUEST,
        payload: Bytes::from(payload),
    }
}

pub(crate) fn decode_node_status_request(payload: &[u8]) -> Option<(u64, bool)> {
    let request_id = u64::from_le_bytes(payload.get(..8)?.try_into().ok()?);
    match payload.len() {
        8 => Some((request_id, false)),
        9 => match payload[8] {
            0 => Some((request_id, false)),
            1 => Some((request_id, true)),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct NodeStatusDynamic {
    pub sessions: usize,
    pub panes: usize,
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
}

fn push_node_status_dynamic(
    payload: &mut Vec<u8>,
    request_id: u64,
    dynamic: NodeStatusDynamic,
) -> Option<()> {
    push_status_u64(payload, request_id);
    push_status_u64(payload, u64::try_from(dynamic.sessions).ok()?);
    push_status_u64(payload, u64::try_from(dynamic.panes).ok()?);
    push_optional_count(payload, dynamic.active_panes)?;
    if let Some(memory_bytes) = dynamic.memory_bytes {
        payload.push(1);
        push_status_u64(payload, memory_bytes);
    } else {
        payload.push(0);
    }
    Some(())
}

fn take_node_status_dynamic(
    payload: &[u8],
    position: &mut usize,
) -> Option<(u64, NodeStatusDynamic)> {
    let request_id = take_status_u64(payload, position)?;
    let sessions = usize::try_from(take_status_u64(payload, position)?).ok()?;
    let panes = usize::try_from(take_status_u64(payload, position)?).ok()?;
    let active_panes = take_optional_count(payload, position)?;
    let memory_bytes = match *take_status(payload, position, 1)?.first()? {
        0 => None,
        1 => Some(take_status_u64(payload, position)?),
        _ => return None,
    };
    Some((
        request_id,
        NodeStatusDynamic {
            sessions,
            panes,
            active_panes,
            memory_bytes,
        },
    ))
}

fn node_status_dynamic_encoded_len(dynamic: NodeStatusDynamic) -> usize {
    24 + if dynamic.active_panes.is_some() { 9 } else { 1 }
        + if dynamic.memory_bytes.is_some() { 9 } else { 1 }
}

pub(crate) fn encode_node_status_compact_response(
    request_id: u64,
    dynamic: NodeStatusDynamic,
) -> Option<Frame> {
    let mut payload = Vec::with_capacity(node_status_dynamic_encoded_len(dynamic));
    push_node_status_dynamic(&mut payload, request_id, dynamic)?;
    Some(Frame {
        kind: FRAME_NODE_STATUS_COMPACT_RESPONSE,
        payload: Bytes::from(payload),
    })
}

pub(crate) fn decode_node_status_compact_response(
    payload: &[u8],
) -> Option<(u64, NodeStatusDynamic)> {
    let mut position = 0;
    let decoded = take_node_status_dynamic(payload, &mut position)?;
    (position == payload.len()).then_some(decoded)
}

pub fn encode_node_status_response(request_id: u64, status: &NodeStatus) -> Option<Frame> {
    encode_node_status_response_ref(request_id, status.as_ref())
}

fn node_status_identity_encoded_len(status: &NodeStatusRef<'_>) -> usize {
    let node_len = status.node.map_or(0, |node| {
        4 + node.id.as_str().len()
            + 4
            + node.name.len()
            + 4
            + node.os.len()
            + 4
            + node.arch.len()
            + 4
            + node.tags.iter().map(|tag| 4 + tag.len()).sum::<usize>()
    });
    1 + node_len + 12 + status.endpoint.len() + status.os.len() + status.arch.len()
}

pub(crate) fn encode_node_status_response_ref(
    request_id: u64,
    status: NodeStatusRef<'_>,
) -> Option<Frame> {
    let dynamic = NodeStatusDynamic {
        sessions: status.sessions,
        panes: status.panes,
        active_panes: status.active_panes,
        memory_bytes: status.memory_bytes,
    };
    let mut payload = Vec::with_capacity(
        node_status_dynamic_encoded_len(dynamic) + node_status_identity_encoded_len(&status),
    );
    push_node_status_dynamic(&mut payload, request_id, dynamic)?;
    if let Some(node) = status.node {
        payload.push(1);
        if !push_status_string(&mut payload, node.id.as_str())
            || !push_status_string(&mut payload, &node.name)
            || !push_status_string(&mut payload, &node.os)
            || !push_status_string(&mut payload, &node.arch)
            || !push_status_strings(&mut payload, &node.tags)
        {
            return None;
        }
    } else {
        payload.push(0);
    }
    if !push_status_string(&mut payload, status.endpoint)
        || !push_status_string(&mut payload, status.os)
        || !push_status_string(&mut payload, status.arch)
    {
        return None;
    }
    Some(Frame {
        kind: FRAME_NODE_STATUS_RESPONSE,
        payload: Bytes::from(payload),
    })
}

pub fn decode_node_status_response(payload: &[u8]) -> Option<(u64, NodeStatus)> {
    let mut position = 0;
    let (request_id, dynamic) = take_node_status_dynamic(payload, &mut position)?;
    let node = match *take_status(payload, &mut position, 1)?.first()? {
        0 => None,
        1 => {
            let id = take_status_string(payload, &mut position)?;
            let name = take_status_string(payload, &mut position)?;
            let os = take_status_string(payload, &mut position)?;
            let arch = take_status_string(payload, &mut position)?;
            let tags = take_status_strings(payload, &mut position)?;
            Some(NodeInfo {
                id: id.parse().ok()?,
                name,
                os,
                arch,
                tags,
            })
        }
        _ => return None,
    };
    let endpoint = take_status_string(payload, &mut position)?;
    let os = take_status_string(payload, &mut position)?;
    let arch = take_status_string(payload, &mut position)?;
    if position != payload.len() {
        return None;
    }
    Some((
        request_id,
        NodeStatus {
            node: node.map(std::sync::Arc::new),
            endpoint: endpoint.into(),
            os: os.into(),
            arch: arch.into(),
            sessions: dynamic.sessions,
            panes: dynamic.panes,
            active_panes: dynamic.active_panes,
            memory_bytes: dynamic.memory_bytes,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_event_batches_roundtrip_without_payload_copies() {
        let first = Frame::json(FRAME_EVENT, &serde_json::json!({"n": 1})).unwrap();
        let second = Frame::json(FRAME_EVENT, &serde_json::json!({"n": 2})).unwrap();
        let batch = encode_event_batch_zstd(&[first, second]).unwrap();
        let decoded = decode_event_batch_zstd(&batch.payload).unwrap();
        assert_eq!(decoded.len(), 2);
        assert_eq!(
            decoded[0].payload,
            serde_json::to_vec(&serde_json::json!({"n": 1})).unwrap()
        );
        assert_eq!(
            decoded[1].payload,
            serde_json::to_vec(&serde_json::json!({"n": 2})).unwrap()
        );
    }

    #[test]
    fn compressed_event_batches_reject_excessive_frame_counts() {
        let payload = zstd::bulk::compress(&1_025_u32.to_le_bytes(), 1).unwrap();
        assert!(decode_event_batch_zstd(&payload).is_none());
    }

    #[tokio::test]
    async fn only_eof_between_frames_is_clean() {
        let frame = [3, 0, 0, 0, FRAME_OUTPUT, 1, 2];
        assert!(read_frame(&mut &frame[..0]).await.unwrap().is_none());
        for end in 1..frame.len() {
            let error = read_frame(&mut &frame[..end]).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        }
    }

    #[tokio::test]
    async fn batched_frames_preserve_wire_order() {
        let first = Frame::json(FRAME_EVENT, &serde_json::json!({"n": 1})).unwrap();
        let second = Frame::json(FRAME_EVENT, &serde_json::json!({"n": 2})).unwrap();
        let mut output = Vec::new();
        write_frames(&mut output, &[first, second]).await.unwrap();
        let mut input = output.as_slice();
        let first = read_frame(&mut input).await.unwrap().unwrap();
        let second = read_frame(&mut input).await.unwrap().unwrap();
        assert_eq!(
            first.payload,
            serde_json::to_vec(&serde_json::json!({"n": 1})).unwrap()
        );
        assert_eq!(
            second.payload,
            serde_json::to_vec(&serde_json::json!({"n": 2})).unwrap()
        );
    }

    #[test]
    fn hello_capabilities_are_optional_for_older_clients() {
        let hello: Hello =
            serde_json::from_str("{\"token\":\"token\",\"protocol\":1,\"client\":\"old-client\"}")
                .unwrap();
        assert!(hello.capabilities.is_empty());
    }

    struct OneByteWriter {
        bytes: Vec<u8>,
    }

    impl AsyncWrite for OneByteWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            if buf.is_empty() {
                return std::task::Poll::Ready(Ok(0));
            }
            self.bytes.push(buf[0]);
            std::task::Poll::Ready(Ok(1))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn vectored_frames_survive_single_byte_partial_writes() {
        let frame = Frame {
            kind: FRAME_OUTPUT,
            payload: Bytes::from_static(b"terminal-output"),
        };
        let mut writer = OneByteWriter { bytes: Vec::new() };
        write_frame(&mut writer, &frame).await.unwrap();
        let mut expected = ((frame.payload.len() + 1) as u32).to_le_bytes().to_vec();
        expected.push(FRAME_OUTPUT);
        expected.extend_from_slice(&frame.payload);
        assert_eq!(writer.bytes, expected);
    }

    #[test]
    fn sequenced_input_frames_round_trip() {
        let payload = encode_input_v2(42, 7, b"input bytes");
        let (stream, sequence, bytes) = decode_input_v2(&payload).unwrap();
        assert_eq!(stream, 42);
        assert_eq!(sequence, 7);
        assert_eq!(&bytes[..], b"input bytes");
        assert!(decode_input_v2(&payload.slice(..15)).is_none());

        let ack = encode_input_ack(7);
        assert_eq!(decode_input_ack(&ack), Some(7));
        assert!(decode_input_ack(&ack[..7]).is_none());
    }

    #[test]
    fn stream_pane_require_unwatched_defaults_to_shared_streams() {
        let request: Request = serde_json::from_str(
            r#"{"StreamPane":{"pane":"pane:00000000-0000-0000-0000-000000000002","session":null,"rows":null,"cols":null,"compressed":false,"since_output_offset":null,"after":null}}"#,
        )
        .unwrap();
        let Request::StreamPane {
            require_unwatched, ..
        } = request
        else {
            panic!("unexpected request variant");
        };
        assert!(!require_unwatched);
    }

    fn stream_capture_result(scrollback_generation: Option<u64>) -> CaptureResult {
        CaptureResult {
            pane: "pane:00000000-0000-0000-0000-000000000002".parse().unwrap(),
            bytes_base64: String::new(),
            binary: true,
            binary_bytes: Some(Bytes::from_static(b"baseline")),
            encoding: None,
            status: crate::model::PaneStatus::Running,
            revision: "stream-binary:42".into(),
            unchanged: false,
            output_offset: Some(42),
            output_delta: false,
            available_from: Some(0),
            resumed: false,
            scrollback_complete: true,
            scrollback_generation,
        }
    }

    #[test]
    fn stream_response_metadata_round_trips_when_negotiated() {
        let result = stream_capture_result(Some(1_234));
        let frame = encode_stream_response_with_metadata(7, &result, true).unwrap();
        let (request_id, decoded) = decode_stream_response(&frame.payload).unwrap();
        assert_eq!(request_id, 7);
        assert_eq!(decoded.pane, result.pane);
        assert_eq!(decoded.scrollback_generation, Some(1_234));
        assert_eq!(
            decoded.binary_bytes.as_deref(),
            Some(b"baseline".as_slice())
        );
    }

    #[test]
    fn stream_response_legacy_encoding_omits_metadata() {
        let result = stream_capture_result(Some(1_234));
        let frame = encode_stream_response(7, &result).unwrap();
        let (request_id, decoded) = decode_stream_response(&frame.payload).unwrap();
        assert_eq!(request_id, 7);
        assert_eq!(decoded.scrollback_generation, None);
        assert_eq!(
            decoded.binary_bytes.as_deref(),
            Some(b"baseline".as_slice())
        );
    }

    #[test]
    fn capture_result_json_defaults_missing_scrollback_generation() {
        let encoded = serde_json::to_string(&stream_capture_result(Some(1_234))).unwrap();
        assert!(encoded.contains("\"scrollback_generation\":1234"));
        let decoded: CaptureResult = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.scrollback_generation, Some(1_234));

        let encoded = serde_json::to_string(&stream_capture_result(None)).unwrap();
        assert!(!encoded.contains("scrollback_generation"));
        let decoded: CaptureResult = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.scrollback_generation, None);
    }

    #[test]
    fn compact_node_status_requests_and_responses_round_trip() {
        let legacy = encode_node_status_request(42);
        assert_eq!(
            decode_node_status_request(&legacy.payload),
            Some((42, false))
        );
        let compact = encode_node_status_request_mode(42, true);
        assert_eq!(compact.payload.len(), 9);
        assert_eq!(
            decode_node_status_request(&compact.payload),
            Some((42, true))
        );
        assert_eq!(
            decode_node_status_request(&compact.payload[..8]),
            Some((42, false))
        );
        assert_eq!(decode_node_status_request(&compact.payload[..7]), None);

        let dynamic = NodeStatusDynamic {
            sessions: 3,
            panes: 7,
            active_panes: Some(2),
            memory_bytes: Some(4096),
        };
        let response = encode_node_status_compact_response(42, dynamic).unwrap();
        assert_eq!(response.payload.len(), 42);
        let (request_id, decoded) = decode_node_status_compact_response(&response.payload).unwrap();
        assert_eq!(request_id, 42);
        assert_eq!(decoded.sessions, 3);
        assert_eq!(decoded.panes, 7);
        assert_eq!(decoded.active_panes, Some(2));
        assert_eq!(decoded.memory_bytes, Some(4096));
        assert!(decode_node_status_compact_response(&response.payload[..20]).is_none());
    }

    #[test]
    fn binary_node_status_round_trips_and_rejects_truncation() {
        let mut node = NodeInfo::new("builder");
        node.tags = vec!["linux".into(), "gpu".into()];
        let status = NodeStatus {
            node: Some(std::sync::Arc::new(node.clone())),
            endpoint: "tcp://100.64.0.2:7411".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            sessions: 64,
            panes: 112,
            active_panes: Some(90),
            memory_bytes: Some(1024),
        };
        let frame = encode_node_status_response(42, &status).unwrap();
        assert_eq!(frame.kind, FRAME_NODE_STATUS_RESPONSE);
        let (request_id, decoded) = decode_node_status_response(&frame.payload).unwrap();
        assert_eq!(request_id, 42);
        assert_eq!(decoded.sessions, 64);
        assert_eq!(decoded.panes, 112);
        assert_eq!(decoded.active_panes, Some(90));
        assert_eq!(decoded.memory_bytes, Some(1024));
        assert_eq!(decoded.endpoint, status.endpoint);
        assert_eq!(decoded.node.as_ref().unwrap().id.as_str(), node.id.as_str());
        assert_eq!(decoded.node.as_ref().unwrap().tags, node.tags);
        assert!(decode_node_status_response(&frame.payload[..20]).is_none());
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

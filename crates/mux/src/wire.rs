use crate::model::{
    CaptureFormat, CommandSpec, Event, LayoutPreset, PaneId, PaneInfo, SessionId, SessionInfo,
    SessionInspection, SplitDirection, WindowId, WindowInfo, WindowLayoutPreset,
};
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

pub const MAX_FRAME: usize = 96 * 1024 * 1024;
pub const MAX_CLIPBOARD_BYTES: usize = 8 * 1024 * 1024;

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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelloOk {
    pub protocol: u16,
    pub server: String,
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
    InspectSession {
        target: String,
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
    },
    ListPanes {
        session: Option<String>,
    },
    InspectPane {
        target: String,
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
        since_token: Option<CaptureToken>,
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
        all: bool,
        kinds: Vec<String>,
    },
    SetClipboard {
        selection: String,
        data_base64: String,
    },
    GetClipboard {
        selection: Option<String>,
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
    AutomationRemove {
        targets: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub keep_open: bool,
    pub shell: Option<String>,
    pub shell_none: bool,
    pub interactive: bool,
    pub env: Vec<String>,
    pub label: Option<String>,
    #[serde(default)]
    pub scrollback: Option<usize>,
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

fn capture_bytes_empty(bytes: &std::sync::Arc<str>) -> bool {
    bytes.is_empty()
}

fn capture_token_default(token: &CaptureToken) -> bool {
    *token == CaptureToken::default()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureToken {
    pane: u64,
    revision: u64,
    options: u8,
}

impl CaptureToken {
    pub fn new(pane: u64, revision: u64, options: u8) -> Self {
        Self {
            pane,
            revision,
            options,
        }
    }
}

impl std::fmt::Display for CaptureToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{}:{}:{}",
            self.pane, self.revision, self.options
        )
    }
}

impl std::str::FromStr for CaptureToken {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        let mut parts = value.split(':');
        let pane = parts
            .next()
            .ok_or_else(|| "missing capture token pane".to_string())?
            .parse::<u64>()
            .map_err(|_| "invalid capture token pane")?;
        let revision = parts
            .next()
            .ok_or_else(|| "missing capture token revision".to_string())?
            .parse::<u64>()
            .map_err(|_| "invalid capture token revision")?;
        let options = parts
            .next()
            .ok_or_else(|| "missing capture token options".to_string())?
            .parse::<u8>()
            .map_err(|_| "invalid capture token options")?;
        let token = Self::new(pane, revision, options);
        if parts.next().is_some() {
            return Err("invalid capture token".into());
        }
        Ok(token)
    }
}

impl Serialize for CaptureToken {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for CaptureToken {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaptureResult {
    pub pane: PaneId,
    #[serde(default, skip_serializing_if = "capture_bytes_empty")]
    pub bytes_base64: std::sync::Arc<str>,
    pub status: crate::model::PaneStatus,
    #[serde(default, skip_serializing_if = "capture_token_default")]
    pub capture_token: CaptureToken,
    #[serde(default)]
    pub unchanged: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipboardContents {
    pub selection: String,
    pub bytes_base64: String,
    pub byte_len: usize,
    pub updated_at: chrono::DateTime<chrono::Utc>,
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
pub struct PaneCwdResult {
    pub pane: PaneId,
    pub cwd: String,
    pub pid: Option<u32>,
    pub live: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerStatus {
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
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
pub enum Response {
    Pong,
    ServerStatus(ServerStatus),
    ServerStopped,
    CreatedSession(CreatedSession),
    Sessions(Vec<SessionInfo>),
    Session(SessionInspection),
    CreatedPane(CreatedPane),
    Windows(Vec<WindowInfo>),
    Panes(Vec<PaneInfo>),
    Pane(PaneInfo),
    PaneCwd(PaneCwdResult),
    Capture(CaptureResult),
    Clipboard(ClipboardContents),
    Attach(AttachAccept),
    Wait(WaitResult),
    Renamed(RenameResult),
    EventsSubscribed,
    Automation(AutomationInfo),
    Automations(Vec<AutomationInfo>),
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
    writer.write_all(&len.to_le_bytes()).await?;
    writer.write_u8(frame.kind).await?;
    writer.write_all(&frame.payload).await?;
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

pub fn decode_input(payload: &[u8]) -> Option<(String, &[u8])> {
    if payload.len() < 2 {
        return None;
    }
    let len = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
    if payload.len() < 2 + len {
        return None;
    }
    let id = std::str::from_utf8(&payload[2..2 + len]).ok()?.to_owned();
    Some((id, &payload[2 + len..]))
}

pub fn encode_event(event: &Event) -> std::io::Result<Frame> {
    Frame::json(FRAME_EVENT, event)
}

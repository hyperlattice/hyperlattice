use crate::model::{
    CaptureFormat, CommandSpec, Event, PaneId, PaneInfo, PaneStatus, SessionId, SessionInfo,
    SessionInspection, SplitDirection, WindowId, WindowInfo,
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
pub const FRAME_CAPTURE_RESPONSE: u8 = 10;
pub const FRAME_COMPRESSED: u8 = 128;

const COMPRESSION_THRESHOLD: usize = 1024;

pub const MAX_FRAME: usize = 96 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    pub token: String,
    pub protocol: u16,
    pub client: String,
    #[serde(default)]
    pub compression: bool,
    #[serde(default)]
    pub binary_capture: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelloOk {
    pub protocol: u16,
    pub server: String,
    #[serde(default)]
    pub compression: bool,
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
    ClosePanes {
        targets: Vec<String>,
        session: Option<String>,
    },
    CloseWindow {
        target: String,
        session: Option<String>,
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
    SubscribeEvents {
        session: Option<String>,
        all: bool,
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
    pub status: PaneStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinaryCaptureResult {
    pub pane: PaneId,
    pub bytes: Bytes,
    pub status: PaneStatus,
}

impl BinaryCaptureResult {
    pub fn into_legacy(self) -> CaptureResult {
        CaptureResult {
            pane: self.pane,
            bytes_base64: base64::engine::general_purpose::STANDARD.encode(&self.bytes),
            status: self.status,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CaptureResponseHeader {
    pane: PaneId,
    status: PaneStatus,
}

pub fn encode_capture_response(
    request_id: u64,
    capture: &BinaryCaptureResult,
) -> std::io::Result<Frame> {
    let header = serde_json::to_vec(&CaptureResponseHeader {
        pane: capture.pane.clone(),
        status: capture.status.clone(),
    })
    .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let header_len = u32::try_from(header.len()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "capture header too large")
    })?;
    let mut payload = Vec::with_capacity(12 + header.len());
    payload.extend_from_slice(&request_id.to_le_bytes());
    payload.extend_from_slice(&header_len.to_le_bytes());
    payload.extend_from_slice(&header);
    Ok(Frame {
        kind: FRAME_CAPTURE_RESPONSE,
        payload: Bytes::from(payload),
        tail: Some(capture.bytes.clone()),
    })
}

pub fn decode_capture_response(payload: Bytes) -> Option<(u64, BinaryCaptureResult)> {
    if payload.len() < 12 {
        return None;
    }
    let request_id = u64::from_le_bytes(payload[..8].try_into().ok()?);
    let header_len = u32::from_le_bytes(payload[8..12].try_into().ok()?) as usize;
    let header_end = 12_usize.checked_add(header_len)?;
    if payload.len() < header_end {
        return None;
    }
    let header: CaptureResponseHeader = serde_json::from_slice(&payload[12..header_end]).ok()?;
    Some((
        request_id,
        BinaryCaptureResult {
            pane: header.pane,
            bytes: payload.slice(header_end..),
            status: header.status,
        },
    ))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerStatus {
    pub version: String,
    pub pid: u32,
    pub endpoint: String,
    pub sessions: usize,
    pub panes: usize,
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
    Capture(CaptureResult),
    Attach(AttachAccept),
    Wait(WaitResult),
    EventsSubscribed,
    Done,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub kind: u8,
    pub payload: Bytes,
    pub tail: Option<Bytes>,
}

impl Frame {
    pub fn json(kind: u8, value: &impl Serialize) -> std::io::Result<Self> {
        let payload = serde_json::to_vec(value)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        Ok(Self {
            kind,
            payload: Bytes::from(payload),
            tail: None,
        })
    }

    pub fn parse_json<'a, T: Deserialize<'a>>(&'a self) -> std::io::Result<T> {
        serde_json::from_slice(&self.payload)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    }

    fn payload_len(&self) -> usize {
        self.payload.len() + self.tail.as_ref().map_or(0, bytes::Bytes::len)
    }

    fn contiguous_payload(&self) -> Bytes {
        let Some(tail) = &self.tail else {
            return self.payload.clone();
        };
        let mut payload = Vec::with_capacity(self.payload_len());
        payload.extend_from_slice(&self.payload);
        payload.extend_from_slice(tail);
        Bytes::from(payload)
    }
}

pub async fn write_frame<W>(writer: &mut W, frame: &Frame) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    write_frame_with_compression(writer, frame, false).await
}

fn compressed_frame_payload(frame: &Frame) -> Vec<u8> {
    use miniz_oxide::deflate::core::{
        CompressorOxide, TDEFLFlush, TDEFLStatus, compress_to_output,
        create_comp_flags_from_zip_params,
    };

    let payload_len = frame.payload_len();
    let mut wrapped = Vec::with_capacity(payload_len / 8 + 64);
    wrapped.push(frame.kind);
    wrapped.extend_from_slice(&(payload_len as u32).to_le_bytes());
    let flags = create_comp_flags_from_zip_params(1, 0, 0);
    let mut compressor = CompressorOxide::new(flags);
    let tail = frame.tail.as_deref().unwrap_or(&[]);
    let segments = [&frame.payload[..], tail];
    let mut streamed = true;
    for (index, segment) in segments.into_iter().enumerate() {
        let last = index + 1 == 2;
        let flush = if last {
            TDEFLFlush::Finish
        } else {
            TDEFLFlush::None
        };
        let (status, consumed) = compress_to_output(&mut compressor, segment, flush, |bytes| {
            wrapped.extend_from_slice(bytes);
            true
        });
        let valid = consumed == segment.len()
            && if last {
                status == TDEFLStatus::Done
            } else {
                status == TDEFLStatus::Okay
            };
        if !valid {
            streamed = false;
            break;
        }
    }
    if streamed {
        return wrapped;
    }

    let payload = frame.contiguous_payload();
    let data = miniz_oxide::deflate::compress_to_vec(&payload, 1);
    let mut wrapped = Vec::with_capacity(data.len() + 5);
    wrapped.push(frame.kind);
    wrapped.extend_from_slice(&(payload_len as u32).to_le_bytes());
    wrapped.extend_from_slice(&data);
    wrapped
}

pub async fn write_frame_with_compression<W>(
    writer: &mut W,
    frame: &Frame,
    compression: bool,
) -> std::io::Result<()>
where
    W: AsyncWrite + Unpin,
{
    let uncompressed_len = frame.payload_len();
    let compress =
        compression && uncompressed_len >= COMPRESSION_THRESHOLD && frame.kind != FRAME_COMPRESSED;
    let compressed_payload = if compress {
        let wrapped = compressed_frame_payload(frame);
        (wrapped.len() < uncompressed_len).then_some(wrapped)
    } else {
        None
    };
    let (kind, payload, tail) = match compressed_payload {
        Some(payload) => (FRAME_COMPRESSED, Bytes::from(payload), None),
        None => (frame.kind, frame.payload.clone(), frame.tail.clone()),
    };
    let len = u32::try_from(payload.len() + tail.as_ref().map_or(0, Bytes::len) + 1)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    let len = len.to_le_bytes();
    let header = [len[0], len[1], len[2], len[3], kind];
    let payload = bytes::Buf::chain(payload, tail.unwrap_or_default());
    let mut framed = bytes::Buf::chain(&header[..], payload);
    writer.write_all_buf(&mut framed).await?;
    writer.flush().await
}

pub async fn read_frame<R>(reader: &mut R) -> std::io::Result<Option<Frame>>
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
    if len == 0 || len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid frame length",
        ));
    }
    let kind = reader.read_u8().await?;
    let mut payload = vec![0_u8; len - 1];
    reader.read_exact(&mut payload).await?;
    if kind != FRAME_COMPRESSED {
        return Ok(Some(Frame {
            kind,
            payload: Bytes::from(payload),
            tail: None,
        }));
    }
    if payload.len() < 5 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "short compressed frame",
        ));
    }
    let original_kind = payload[0];
    let uncompressed_len =
        u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]) as usize;
    if uncompressed_len == 0 || uncompressed_len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid compressed frame length",
        ));
    }
    let decompressed = miniz_oxide::inflate::decompress_to_vec_with_limit(
        &payload[5..],
        uncompressed_len.saturating_add(1),
    )
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad compressed frame"))?;
    if decompressed.len() != uncompressed_len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "compressed frame length mismatch",
        ));
    }
    Ok(Some(Frame {
        kind: original_kind,
        payload: Bytes::from(decompressed),
        tail: None,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_capture_frames_roundtrip_and_share_payload_storage() {
        let capture = BinaryCaptureResult {
            pane: PaneId::new(),
            bytes: Bytes::from(vec![b'x'; 8192]),
            status: PaneStatus::Running,
        };
        let frame = encode_capture_response(42, &capture).unwrap();
        assert_eq!(frame.kind, FRAME_CAPTURE_RESPONSE);
        assert_eq!(
            frame.tail.as_deref().unwrap().as_ptr(),
            capture.bytes.as_ptr()
        );
        let complete = frame.contiguous_payload();
        let header_len = u32::from_le_bytes(complete[8..12].try_into().unwrap()) as usize;
        let bytes_offset = 12 + header_len;
        let (request_id, decoded) = decode_capture_response(complete.clone()).unwrap();
        assert_eq!(request_id, 42);
        assert_eq!(decoded.pane, capture.pane);
        assert_eq!(decoded.status, capture.status);
        assert_eq!(decoded.bytes, capture.bytes);
        assert_eq!(decoded.bytes.as_ptr(), complete[bytes_offset..].as_ptr());
    }

    #[test]
    fn binary_capture_frames_reject_truncated_payloads() {
        assert!(decode_capture_response(Bytes::from_static(&[1, 2, 3])).is_none());
    }

    #[tokio::test]
    async fn segmented_capture_frames_round_trip_compressed() {
        let capture = BinaryCaptureResult {
            pane: PaneId::new(),
            bytes: Bytes::from(vec![b'x'; 64 * 1024]),
            status: PaneStatus::Running,
        };
        let frame = encode_capture_response(7, &capture).unwrap();
        let (mut writer, mut reader) = tokio::io::duplex(128 * 1024);
        write_frame_with_compression(&mut writer, &frame, true)
            .await
            .unwrap();
        drop(writer);
        let decoded = read_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!(decoded.kind, FRAME_CAPTURE_RESPONSE);
        let (request_id, decoded_capture) = decode_capture_response(decoded.payload).unwrap();
        assert_eq!(request_id, 7);
        assert_eq!(decoded_capture.bytes, capture.bytes);
    }

    #[tokio::test]
    async fn negotiated_large_frames_round_trip_compressed() {
        let payload = Bytes::from(vec![b'x'; 64 * 1024]);
        let frame = Frame {
            kind: FRAME_SNAPSHOT,
            payload,
            tail: None,
        };
        let (mut writer, mut reader) = tokio::io::duplex(128 * 1024);
        write_frame_with_compression(&mut writer, &frame, true)
            .await
            .unwrap();
        drop(writer);
        let decoded = read_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!(decoded.kind, frame.kind);
        assert_eq!(decoded.payload, frame.payload);
    }

    #[tokio::test]
    async fn large_compressed_frames_are_much_smaller_on_the_wire() {
        let payload = Bytes::from(vec![b'x'; 64 * 1024]);
        let frame = Frame {
            kind: FRAME_SNAPSHOT,
            payload,
            tail: None,
        };
        let (mut writer, mut reader) = tokio::io::duplex(128 * 1024);
        write_frame_with_compression(&mut writer, &frame, true)
            .await
            .unwrap();
        drop(writer);
        let mut encoded = Vec::new();
        reader.read_to_end(&mut encoded).await.unwrap();
        assert!(encoded.len() < 1024, "encoded size: {}", encoded.len());
    }

    #[tokio::test]
    async fn unnegotiated_frames_keep_their_original_format() {
        let payload = Bytes::from(vec![b'x'; 64 * 1024]);
        let frame = Frame {
            kind: FRAME_SNAPSHOT,
            payload: payload.clone(),
            tail: None,
        };
        let (mut writer, mut reader) = tokio::io::duplex(128 * 1024);
        write_frame(&mut writer, &frame).await.unwrap();
        drop(writer);
        let decoded = read_frame(&mut reader).await.unwrap().unwrap();
        assert_eq!(decoded.kind, FRAME_SNAPSHOT);
        assert_eq!(decoded.payload, payload);
    }
    #[tokio::test]
    async fn vectored_writers_receive_a_frame_in_one_write() {
        #[derive(Default)]
        struct CountingWriter {
            data: Vec<u8>,
            write_calls: usize,
            vectored_calls: usize,
        }

        impl AsyncWrite for CountingWriter {
            fn poll_write(
                mut self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                buf: &[u8],
            ) -> std::task::Poll<std::io::Result<usize>> {
                self.write_calls += 1;
                self.data.extend_from_slice(buf);
                std::task::Poll::Ready(Ok(buf.len()))
            }

            fn poll_write_vectored(
                mut self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
                bufs: &[std::io::IoSlice<'_>],
            ) -> std::task::Poll<std::io::Result<usize>> {
                self.write_calls += 1;
                self.vectored_calls += 1;
                let mut written = 0;
                for buf in bufs {
                    self.data.extend_from_slice(buf);
                    written += buf.len();
                }
                std::task::Poll::Ready(Ok(written))
            }

            fn is_write_vectored(&self) -> bool {
                true
            }

            fn poll_flush(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }

            fn poll_shutdown(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<std::io::Result<()>> {
                std::task::Poll::Ready(Ok(()))
            }
        }

        let frame = Frame {
            kind: FRAME_INPUT,
            payload: Bytes::from_static(b"input"),
            tail: None,
        };
        let mut writer = CountingWriter::default();
        write_frame(&mut writer, &frame).await.unwrap();
        assert_eq!(writer.write_calls, 1);
        assert_eq!(writer.vectored_calls, 1);
        assert_eq!(writer.data.len(), frame.payload.len() + 5);
    }
}

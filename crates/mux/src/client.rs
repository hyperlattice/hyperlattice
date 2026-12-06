use crate::model::{CaptureFormat, Event, PaneId};
use crate::server::{connect_stream, read_server_file, start_detached};
use crate::wire::{self, Frame, Request, RequestEnvelope, Response, ResponseEnvelope};
use base64::Engine as _;
use bytes::Bytes;
use eyre::{Result, bail, eyre};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot, watch};

enum PendingResponse {
    Standard(Response),
    Capture(wire::BinaryCaptureResult),
}

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<PendingResponse, String>>>>>;

pub struct MuxClient {
    writer: tokio::sync::Mutex<tokio::io::WriteHalf<tokio::net::TcpStream>>,
    pending: PendingRequests,
    next: AtomicU64,
    compression: bool,
    events: broadcast::Sender<Event>,
    snapshots: watch::Sender<Option<Bytes>>,
    _read_task: tokio::task::JoinHandle<()>,
}

impl MuxClient {
    pub async fn connect_root(root: &Path, autostart: bool) -> Result<Self> {
        if autostart {
            ensure_server(root).await?;
        }
        let file = read_server_file(root).ok_or_else(|| eyre!("mux server is not running"))?;
        Self::connect(&file.endpoint, &file.token).await
    }

    pub async fn connect(endpoint: &str, token: &str) -> Result<Self> {
        let stream = connect_stream(endpoint).await?;
        stream.set_nodelay(true)?;
        let (mut reader, mut writer) = tokio::io::split(stream);
        wire::write_frame(
            &mut writer,
            &Frame::json(
                wire::FRAME_HELLO,
                &wire::Hello {
                    token: token.to_owned(),
                    protocol: crate::model::PROTOCOL_VERSION,
                    client: "hyperlattice-cli".into(),
                    compression: true,
                    binary_capture: true,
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
        let compression = hello.parse_json::<wire::HelloOk>()?.compression;
        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(256);
        let (snapshots, _) = watch::channel(None);
        let read_pending = Arc::clone(&pending);
        let read_events = events.clone();
        let read_snapshots = snapshots.clone();
        let read_task = tokio::spawn(async move {
            loop {
                let frame = match wire::read_frame(&mut reader).await {
                    Ok(Some(frame)) => frame,
                    _ => break,
                };
                match frame.kind {
                    wire::FRAME_RESPONSE => {
                        if let Ok(envelope) = frame.parse_json::<ResponseEnvelope>() {
                            let sender = read_pending.lock().unwrap().remove(&envelope.request_id);
                            if let Some(sender) = sender {
                                let result = match (envelope.response, envelope.error) {
                                    (Some(response), _) => Ok(PendingResponse::Standard(response)),
                                    (_, Some(error)) => Err(error),
                                    _ => Err("empty mux response".into()),
                                };
                                let _ = sender.send(result);
                            }
                        }
                    }
                    wire::FRAME_CAPTURE_RESPONSE => {
                        if let Some((request_id, capture)) =
                            wire::decode_capture_response(frame.payload)
                        {
                            let sender = read_pending.lock().unwrap().remove(&request_id);
                            if let Some(sender) = sender {
                                let _ = sender.send(Ok(PendingResponse::Capture(capture)));
                            }
                        }
                    }
                    wire::FRAME_EVENT => {
                        if let Ok(event) = frame.parse_json::<Event>() {
                            let _ = read_events.send(event);
                        }
                    }
                    wire::FRAME_SNAPSHOT => {
                        read_snapshots.send_replace(Some(frame.payload));
                    }
                    _ => {}
                }
            }
            for (_, sender) in read_pending.lock().unwrap().drain() {
                let _ = sender.send(Err("mux server disconnected".into()));
            }
        });
        Ok(Self {
            writer: tokio::sync::Mutex::new(writer),
            compression,
            pending,
            next: AtomicU64::new(1),
            events,
            snapshots,
            _read_task: read_task,
        })
    }

    async fn send_request(
        &self,
        op: Request,
    ) -> Result<oneshot::Receiver<Result<PendingResponse, String>>> {
        let request_id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(request_id, sender);
        let frame = Frame::json(wire::FRAME_REQUEST, &RequestEnvelope { request_id, op })?;
        {
            let mut writer = self.writer.lock().await;
            if let Err(error) =
                wire::write_frame_with_compression(&mut *writer, &frame, self.compression).await
            {
                self.pending.lock().unwrap().remove(&request_id);
                return Err(error.into());
            }
        }
        Ok(receiver)
    }

    pub async fn request(&self, op: Request) -> Result<Response> {
        let receiver = self.send_request(op).await?;
        match receiver
            .await
            .map_err(|_| eyre!("mux response task stopped"))?
        {
            Ok(PendingResponse::Standard(response)) => Ok(response),
            Ok(PendingResponse::Capture(capture)) => Ok(Response::Capture(capture.into_legacy())),
            Err(error) => bail!(error),
        }
    }

    pub async fn capture(
        &self,
        pane: Option<String>,
        session: Option<String>,
        window: Option<String>,
        format: CaptureFormat,
        trim: bool,
        unwrap: bool,
    ) -> Result<wire::BinaryCaptureResult> {
        let receiver = self
            .send_request(Request::Capture {
                pane,
                session,
                window,
                format,
                trim,
                unwrap,
            })
            .await?;
        match receiver
            .await
            .map_err(|_| eyre!("mux response task stopped"))?
        {
            Ok(PendingResponse::Capture(capture)) => Ok(capture),
            Ok(PendingResponse::Standard(Response::Capture(capture))) => {
                let bytes =
                    base64::engine::general_purpose::STANDARD.decode(capture.bytes_base64)?;
                Ok(wire::BinaryCaptureResult {
                    pane: capture.pane,
                    bytes: Bytes::from(bytes),
                    status: capture.status,
                })
            }
            Ok(PendingResponse::Standard(_)) => bail!("unexpected mux capture response"),
            Err(error) => bail!(error),
        }
    }

    pub async fn input(&self, pane: &PaneId, bytes: &[u8]) -> Result<()> {
        let frame = Frame {
            kind: wire::FRAME_INPUT,
            payload: wire::encode_input(pane, bytes),
            tail: None,
        };
        let mut writer = self.writer.lock().await;
        wire::write_frame_with_compression(&mut *writer, &frame, self.compression).await?;
        Ok(())
    }

    pub async fn detach(&self) -> Result<()> {
        let frame = Frame {
            kind: wire::FRAME_DETACH,
            payload: Bytes::new(),
            tail: None,
        };
        let mut writer = self.writer.lock().await;
        wire::write_frame_with_compression(&mut *writer, &frame, self.compression).await?;
        Ok(())
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn snapshots(&self) -> watch::Receiver<Option<Bytes>> {
        self.snapshots.subscribe()
    }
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

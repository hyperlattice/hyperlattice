use crate::model::{Event, PaneId};
use crate::server::{connect_stream, read_server_file, start_detached};
use crate::wire::{self, Frame, Request, RequestEnvelope, Response, ResponseEnvelope};
use bytes::Bytes;
use eyre::{Result, bail, eyre};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{broadcast, oneshot, watch};

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Response, String>>>>>;

pub struct MuxClient {
    writer: tokio::sync::Mutex<tokio::io::WriteHalf<tokio::net::TcpStream>>,
    pending: PendingRequests,
    next: AtomicU64,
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
                                    (Some(response), _) => Ok(response),
                                    (_, Some(error)) => Err(error),
                                    _ => Err("empty mux response".into()),
                                };
                                let _ = sender.send(result);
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
            pending,
            next: AtomicU64::new(1),
            events,
            snapshots,
            _read_task: read_task,
        })
    }

    pub async fn request(&self, op: Request) -> Result<Response> {
        let request_id = self.next.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(request_id, sender);
        let frame = Frame::json(wire::FRAME_REQUEST, &RequestEnvelope { request_id, op })?;
        {
            let mut writer = self.writer.lock().await;
            wire::write_frame(&mut *writer, &frame).await?;
        }
        receiver
            .await
            .map_err(|_| eyre!("mux response task stopped"))?
            .map_err(|error| eyre!(error))
    }

    pub async fn cycle_window(&self, session: Option<String>, reverse: bool) -> Result<()> {
        let target = match session {
            Some(target) => target,
            None => {
                let Response::Sessions(mut sessions) = self.request(Request::ListSessions).await?
                else {
                    bail!("unexpected mux response");
                };
                if sessions.len() != 1 {
                    bail!("no session selected");
                }
                sessions.remove(0).id.as_str().to_owned()
            }
        };
        let Response::Session(inspection) = self
            .request(Request::InspectSession {
                target: target.clone(),
            })
            .await?
        else {
            bail!("unexpected mux response");
        };
        if inspection.windows.is_empty() {
            bail!("session has no windows");
        }
        let count = inspection.windows.len();
        let active = inspection
            .windows
            .iter()
            .position(|window| window.active)
            .unwrap_or(0);
        let next = if reverse {
            (active + count - 1) % count
        } else {
            (active + 1) % count
        };
        self.request(Request::Focus {
            session: Some(inspection.session.id.to_string()),
            target: (next + 1).to_string(),
        })
        .await?;
        Ok(())
    }

    pub async fn input(&self, pane: &PaneId, bytes: &[u8]) -> Result<()> {
        let frame = Frame {
            kind: wire::FRAME_INPUT,
            payload: wire::encode_input(pane, bytes),
        };
        let mut writer = self.writer.lock().await;
        wire::write_frame(&mut *writer, &frame).await?;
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

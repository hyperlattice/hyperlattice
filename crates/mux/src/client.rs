use crate::model::{Event, PaneId};
use crate::render::{
    Snapshot, apply_snapshot_delta, decode_snapshot, decode_snapshot_lz4, decode_snapshot_zstd_with,
};
use crate::server::{connect_stream, read_server_file, start_detached};
use crate::wire::{self, Frame, Request, RequestEnvelope, Response, ResponseEnvelope};
use bytes::Bytes;
use eyre::{Result, bail, eyre};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::AsyncWriteExt as _;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{broadcast, oneshot, watch};

type PendingRequests = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Response, String>>>>>;
type TransportReader = Box<dyn AsyncRead + Unpin + Send>;
type TransportWriter = Box<dyn AsyncWrite + Unpin + Send>;

struct Transport {
    reader: TransportReader,
    writer: TransportWriter,
    _child: Option<tokio::process::Child>,
}

pub struct MuxClient {
    writer: tokio::sync::Mutex<TransportWriter>,
    _transport_child: Option<tokio::process::Child>,
    pending: PendingRequests,
    next: AtomicU64,
    events: broadcast::Sender<Event>,
    snapshots: watch::Sender<Option<Snapshot>>,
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
        let Transport {
            mut reader,
            mut writer,
            _child,
        } = open_transport(endpoint).await?;
        wire::write_frame(
            &mut writer,
            &Frame::json(
                wire::FRAME_HELLO,
                &wire::Hello {
                    token: token.to_owned(),
                    protocol: crate::model::PROTOCOL_VERSION,
                    client: "hyperlattice-cli".into(),
                    capabilities: vec![
                        wire::CAPABILITY_SNAPSHOT_LZ4.into(),
                        wire::CAPABILITY_SNAPSHOT_ZSTD.into(),
                        wire::CAPABILITY_SNAPSHOT_DELTA.into(),
                        wire::CAPABILITY_CAPTURE_ZSTD.into(),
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
        let pending: PendingRequests = Arc::new(Mutex::new(HashMap::new()));
        let (events, _) = broadcast::channel(256);
        let (snapshots, _) = watch::channel(None);
        let read_pending = Arc::clone(&pending);
        let read_events = events.clone();
        let read_snapshots = snapshots.clone();
        let read_task = tokio::spawn(async move {
            let mut current_snapshot = None;
            let mut zstd_decompressor = None;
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
                    _ => {}
                }
            }
            for (_, sender) in read_pending.lock().unwrap().drain() {
                let _ = sender.send(Err("mux server disconnected".into()));
            }
            let _ = read_events.send(Event::new("mux_disconnected"));
        });
        Ok(Self {
            writer: tokio::sync::Mutex::new(writer),
            _transport_child: _child,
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

    pub async fn input(&self, pane: &PaneId, bytes: &[u8]) -> Result<()> {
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
        writer.write_all(&header).await?;
        writer.write_all(bytes).await?;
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

    pub fn snapshots(&self) -> watch::Receiver<Option<Snapshot>> {
        self.snapshots.subscribe()
    }
}

fn parse_ssh_endpoint(endpoint: &str) -> Result<(String, Option<String>, String)> {
    let Some(rest) = endpoint.strip_prefix("ssh://") else {
        bail!("not an ssh endpoint");
    };
    let (target, path) = rest.split_once('/').unwrap_or((rest, ""));
    if target.is_empty() || target.bytes().any(|byte| byte.is_ascii_whitespace()) {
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
    if host.is_empty() {
        bail!("invalid ssh mux endpoint host");
    }
    let target = match login {
        Some(login) => format!("{login}@{host}"),
        None => host.to_owned(),
    };
    Ok((target, port, remote))
}

async fn open_transport(endpoint: &str) -> Result<Transport> {
    if endpoint.starts_with("ssh://") {
        let (target, port, remote) = parse_ssh_endpoint(endpoint)?;
        let mut command = tokio::process::Command::new("ssh");
        command
            .arg("-T")
            .arg("-o")
            .arg("BatchMode=yes")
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
    use super::parse_ssh_endpoint;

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
}

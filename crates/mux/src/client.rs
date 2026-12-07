use crate::model::{Event, PaneId};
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

    pub async fn connect_ssh_existing(endpoint: &str) -> Result<Self> {
        connect_ssh_once(endpoint).await
    }

    pub async fn connect_ssh(endpoint: &str) -> Result<Self> {
        match connect_ssh_once(endpoint).await {
            Ok(client) => Ok(client),
            Err(error) => {
                if !matches!(
                    discover_ssh_token(endpoint).await,
                    Err(SshDiscoveryError::Unavailable)
                ) || !start_ssh_server(endpoint).await
                {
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
                Self::connect_transport(transport, &token).await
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

    pub fn snapshots(&self) -> watch::Receiver<Option<Bytes>> {
        self.snapshots.subscribe()
    }
}

pub fn validate_ssh_endpoint(endpoint: &str) -> Result<()> {
    parse_ssh_endpoint(endpoint).map(|_| ())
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

async fn connect_ssh_once(endpoint: &str) -> Result<MuxClient> {
    let discovery = async move {
        discover_ssh_token(endpoint)
            .await
            .map_err(eyre::Error::from)
    };
    let transport = open_transport(endpoint);
    let (token, transport) = tokio::try_join!(discovery, transport)?;
    MuxClient::connect_transport(transport, &token).await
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
    let root = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            let home = std::env::var_os("HOME")?;
            let dir = std::path::PathBuf::from(home).join(".cache/hyperlattice/ssh");
            std::fs::create_dir_all(&dir).ok()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
            }
            Some(dir)
        });
    let Some(root) = root else {
        return Vec::new();
    };
    vec![
        "-o".into(),
        "ControlMaster=auto".into(),
        "-o".into(),
        "ControlPersist=60".into(),
        "-o".into(),
        format!("ControlPath={}", root.join("%C").display()),
    ]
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
    use super::{connection_info_token, parse_ssh_endpoint};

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
    #[test]
    fn connection_info_tolerates_login_banner_noise() {
        let output = b"welcome banner\n{\n  \"token\": \"secret\"\n}\ntrailing noise\n";
        assert_eq!(connection_info_token(output).as_deref(), Some("secret"));
    }
}

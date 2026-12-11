use eyre::{Result, bail, eyre};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

pub type TransportReader = Box<dyn AsyncRead + Unpin + Send>;
pub type TransportWriter = Box<dyn AsyncWrite + Unpin + Send>;

pub struct Transport {
    reader: TransportReader,
    writer: TransportWriter,
    _child: Option<tokio::process::Child>,
}

impl AsyncRead for Transport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.reader).poll_read(cx, buf)
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.writer).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.writer).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.writer).poll_shutdown(cx)
    }
}

pub fn validate_ssh_endpoint(endpoint: &str, default_remote: &str) -> Result<()> {
    parse_ssh_endpoint(endpoint, default_remote).map(|_| ())
}

pub fn ssh_remote_address(endpoint: &str, default_remote: &str) -> Result<String> {
    parse_ssh_endpoint(endpoint, default_remote).map(|(_, _, remote)| remote)
}

fn parse_ssh_endpoint(
    endpoint: &str,
    default_remote: &str,
) -> Result<(String, Option<String>, String)> {
    let Some(rest) = endpoint.strip_prefix("ssh://") else {
        bail!("not an ssh endpoint");
    };
    let (target, path) = rest.split_once('/').unwrap_or((rest, ""));
    if target.is_empty()
        || target.starts_with('-')
        || target.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        bail!("invalid ssh endpoint target");
    }
    let remote = if path.is_empty() {
        default_remote.to_owned()
    } else {
        path.trim_start_matches('/').to_owned()
    };
    if remote.is_empty()
        || remote.contains('/')
        || remote.bytes().any(|byte| byte.is_ascii_whitespace())
    {
        bail!("invalid ssh remote address");
    }
    let Some((_, remote_port)) = remote.rsplit_once(':') else {
        bail!("ssh remote address must include a port");
    };
    if remote_port.is_empty() || !remote_port.bytes().all(|byte| byte.is_ascii_digit()) {
        bail!("invalid ssh remote port");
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
        bail!("invalid ssh endpoint host");
    }
    let target = match login {
        Some(login) => format!("{login}@{host}"),
        None => host.to_owned(),
    };
    Ok((target, port, canonicalize_loopback_remote(remote)))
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

fn ssh_control_args() -> Vec<String> {
    let Some(root) = ssh_state_root() else {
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

fn ssh_base_command(port: Option<&str>) -> tokio::process::Command {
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
}

pub fn ssh_command(endpoint: &str, default_remote: &str) -> Result<tokio::process::Command> {
    let (target, port, _remote) = parse_ssh_endpoint(endpoint, default_remote)?;
    let mut command = ssh_base_command(port.as_deref());
    command.arg(target);
    Ok(command)
}

async fn connect_tcp(endpoint: &str) -> Result<TcpStream> {
    let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
    if let Ok(mut socket) = address.parse::<SocketAddr>() {
        if socket.ip().is_unspecified() {
            socket.set_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        }
        return Ok(TcpStream::connect(socket).await?);
    }
    Ok(TcpStream::connect(address).await?)
}

pub async fn open_transport(endpoint: &str, default_ssh_remote: &str) -> Result<Transport> {
    if endpoint.starts_with("ssh://") {
        let (target, port, remote) = parse_ssh_endpoint(endpoint, default_ssh_remote)?;
        let mut command = ssh_base_command(port.as_deref());
        command
            .arg("-W")
            .arg(remote)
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
    let stream = connect_tcp(endpoint).await?;
    stream.set_nodelay(true)?;
    let (reader, writer) = tokio::io::split(stream);
    Ok(Transport {
        reader: Box::new(reader),
        writer: Box::new(writer),
        _child: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_endpoints_parse_target_port_and_remote() {
        let (target, port, remote) = parse_ssh_endpoint(
            "ssh://user@example.com:2222/localhost:7412",
            "127.0.0.1:7412",
        )
        .unwrap();
        assert_eq!(target, "user@example.com");
        assert_eq!(port.as_deref(), Some("2222"));
        assert_eq!(remote, "127.0.0.1:7412");
    }

    #[test]
    fn ssh_endpoint_rejects_non_numeric_remote_ports() {
        assert!(parse_ssh_endpoint("ssh://builder/127.0.0.1:7422evil", "127.0.0.1:7412").is_err());
        assert!(parse_ssh_endpoint("ssh://-oProxyCommand=sh", "127.0.0.1:7412").is_err());
    }

    #[test]
    fn ssh_endpoint_defaults_the_remote_engine_address() {
        let (_, port, remote) = parse_ssh_endpoint("ssh://builder", "127.0.0.1:7412").unwrap();
        assert_eq!(port, None);
        assert_eq!(remote, "127.0.0.1:7412");
    }
}

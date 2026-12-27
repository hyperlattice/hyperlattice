//! How machines reach each other directly: which addresses are fine to use, dialing them,
//! and listening on them.
//!
//! These connections are plain WebSockets. That is acceptable only because what carries them
//! encrypts: Tailscale between its addresses, and SSH through a tunnel to the loopback
//! interface. An address on the internet is therefore neither dialed nor listened on. Plain LAN connections are refused.

use crate::log::note;
use crate::server::{self, Origin, Shared};
use crate::settings::Settings;
use crate::wire::Wire;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::process::Stdio;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Child;
use tokio::task::JoinSet;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(20);
/// Requests are short. Replies are not.
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: usize = 32 * 1024 * 1024;
/// Open connections on one address, and from one machine to it.
const MAX_CONNECTIONS: usize = 64;
const MAX_FROM_ONE: usize = 8;

/// Where another machine can be reached.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Address {
    Direct {
        host: String,
        port: u16,
    },
    /// Through the system's `ssh`, to the port its daemon has on its loopback interface.
    Ssh {
        target: String,
        ssh_port: Option<u16>,
        port: u16,
    },
}

const BAD_ADDRESS: &str =
    "this is not an address; use one that `hyperlattice peer invite` printed, or ssh://user@host";

impl FromStr for Address {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let default = Settings::default().peer_port;
        let port = |text: &str| match text.parse::<u16>() {
            Ok(port) if port != 0 => Ok(port),
            _ => Err(BAD_ADDRESS.to_owned()),
        };
        if let Some(rest) = text.strip_prefix("ssh://") {
            // `ssh://user@host:22/47410`: the last part is only needed for another peer port.
            let (login, peer_port) = rest.split_once('/').unwrap_or((rest, ""));
            let (target, ssh_port) = hl_mux::client::ssh_endpoint_target(&format!("ssh://{login}"))
                .map_err(|_| BAD_ADDRESS)?;
            return Ok(Self::Ssh {
                target,
                ssh_port: ssh_port.as_deref().map(port).transpose()?,
                port: match peer_port {
                    "" => default,
                    text => port(text)?,
                },
            });
        }
        if let Ok(address) = text.parse::<SocketAddr>() {
            return Ok(address.into());
        }
        if let Ok(ip) = text.trim_matches(['[', ']']).parse::<IpAddr>() {
            return Ok(SocketAddr::new(ip, default).into());
        }
        let (host, port) = match text.split_once(':') {
            Some((host, text)) => (host, port(text)?),
            None => (text, default),
        };
        let valid = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_');
        if host.is_empty() || host.len() > 253 || !host.bytes().all(valid) {
            return Err(BAD_ADDRESS.into());
        }
        Ok(Self::Direct {
            host: host.to_owned(),
            port,
        })
    }
}

impl From<SocketAddr> for Address {
    fn from(address: SocketAddr) -> Self {
        Self::Direct {
            host: address.ip().to_string(),
            port: address.port(),
        }
    }
}

impl TryFrom<String> for Address {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl From<Address> for String {
    fn from(address: Address) -> Self {
        address.to_string()
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct { host, port } if host.contains(':') => write!(f, "[{host}]:{port}"),
            Self::Direct { host, port } => write!(f, "{host}:{port}"),
            Self::Ssh {
                target,
                ssh_port,
                port,
            } => {
                write!(f, "ssh://{target}")?;
                if let Some(ssh_port) = ssh_port {
                    write!(f, ":{ssh_port}")?;
                }
                write!(f, "/{port}")
            }
        }
    }
}

pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]),
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

// The IPv4 range is also used for carrier-grade NAT. Never rely on the
// prefix alone to decide whether sending a pairing credential is safe.
async fn on_tailnet(ip: IpAddr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let program = [
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ]
    .into_iter()
    .find(|name| std::path::Path::new(name).exists())
    .unwrap_or("tailscale");
    let mut command = hl_engine::process::command(program);
    command
        .arg("whois")
        .arg(ip.to_string())
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(tokio::time::timeout(CONNECT_TIMEOUT,command.status()).await,Ok(Ok(status)) if status.success())
}

/// Candidate addresses. Each connection also checks with Tailscale.
pub fn private_addresses() -> Vec<IpAddr> {
    let mut addresses: Vec<IpAddr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .map(|interface| interface.ip())
        .filter(|ip| is_private(*ip))
        .collect();
    addresses.sort_by_key(|ip| (ip.is_ipv6(), *ip));
    addresses.dedup();
    addresses
}

/// An open connection to another machine's daemon, which has not been greeted yet.
pub struct Route {
    pub wire: Wire,
    /// Ends with the connection.
    pub tunnel: Option<Child>,
}

pub async fn dial(address: &Address) -> Result<Route, String> {
    match address {
        Address::Direct { host, port } => {
            let stream = connect(host, *port).await?;
            Ok(Route {
                wire: open(stream).await?,
                tunnel: None,
            })
        }
        Address::Ssh {
            target,
            ssh_port,
            port,
        } => {
            let (stream, tunnel) = tunnel(target, *ssh_port, *port).await?;
            Ok(Route {
                wire: open(stream).await?,
                tunnel: Some(tunnel),
            })
        }
    }
}

async fn connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let found = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| "its name could not be looked up in time")?
        .map_err(|error| format!("its name could not be looked up: {error}"))?;
    let (allowed, public): (Vec<SocketAddr>, Vec<SocketAddr>) =
        found.partition(|address| address.ip().is_loopback() || is_private(address.ip()));
    if allowed.is_empty() && !public.is_empty() {
        return Err(format!(
            "{host} is outside Tailscale, where others could read along; use the machine's \
             Tailscale address, or ssh://user@{host}"
        ));
    }
    let first = allowed.first().ok_or("it has no address")?.is_ipv6();
    let (preferred, fallback): (Vec<_>, Vec<_>) = allowed
        .into_iter()
        .partition(|addr| addr.is_ipv6() == first);
    if fallback.is_empty() {
        return connect_family(preferred).await;
    }
    first_route(connect_family(preferred), connect_family(fallback)).await
}

/// Give the resolver's preferred family a head start. If that route stalls, a
/// reachable address in the other family need not wait for its full timeout.
/// Dropping the losing future also stops any pending Tailscale lookup.
async fn first_route<T>(
    preferred: impl Future<Output = Result<T, String>>,
    fallback: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::pin!(preferred, fallback);
    match tokio::time::timeout(Duration::from_millis(250), &mut preferred).await {
        Ok(Ok(stream)) => return Ok(stream),
        Ok(Err(_)) => return fallback.await,
        Err(_) => {}
    }
    tokio::select! {
        result = &mut preferred => match result {
            Ok(stream) => Ok(stream),
            Err(_) => fallback.await,
        },
        result = &mut fallback => match result {
            Ok(stream) => Ok(stream),
            Err(_) => preferred.await,
        }
    }
}

async fn connect_family(addresses: Vec<SocketAddr>) -> Result<TcpStream, String> {
    let mut problem = "it has no address".to_owned();
    for address in addresses {
        if !on_tailnet(address.ip()).await {
            problem = "Tailscale could not identify this machine. Check that tailscale is on PATH or use SSH".into();
            continue;
        }
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(error)) => problem = error.to_string(),
            Err(_) => problem = "it did not answer in time".into(),
        }
    }
    Err(problem)
}

async fn open(stream: TcpStream) -> Result<Wire, String> {
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REPLY_BYTES))
        .max_frame_size(Some(MAX_REPLY_BYTES));
    let handshake =
        tokio_tungstenite::client_async_with_config("ws://hyperlattice/", stream, Some(config));
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Ok(Ok((socket, _))) => Ok(Wire::over(socket)),
        _ => Err("no Hyperlattice daemon accepts connections there".into()),
    }
}

/// Forwards a free loopback port to the loopback interface of the other machine.
async fn tunnel(
    target: &str,
    ssh_port: Option<u16>,
    port: u16,
) -> Result<(TcpStream, Child), String> {
    let local = async {
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        probe.local_addr()
    }
    .await
    .map_err(|error| format!("no free port for an SSH tunnel: {error}"))?;
    let mut command = hl_engine::process::command("ssh");
    command
        .args(["-N", "-T", "-L"])
        .arg(format!("{local}:127.0.0.1:{port}"));
    for option in [
        "BatchMode=yes",
        "ExitOnForwardFailure=yes",
        "ConnectTimeout=10",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
        // A shared connection would keep the tunnel open after this process ends.
        "ControlPath=none",
    ] {
        command.args(["-o", option]);
    }
    if let Some(ssh_port) = ssh_port {
        command.args(["-p", &ssh_port.to_string()]);
    }
    let mut child = command
        .args(["--", target])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot run ssh: {error}"))?;
    let mut errors = child.stderr.take();
    let deadline = tokio::time::Instant::now() + TUNNEL_TIMEOUT;
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            let mut text = String::new();
            if let Some(errors) = &mut errors {
                let _ = errors.take(4096).read_to_string(&mut text).await;
            }
            let reason = text.trim().lines().next_back().unwrap_or("it stopped");
            return Err(format!(
                "ssh: {reason}. Check that `ssh {target}` works without a password"
            ));
        }
        // Windows retries a closed port long after ssh starts listening.
        // Bound each loopback probe while retaining the tunnel deadline.
        if let Ok(stream) = crate::client::reach(local).await {
            if let Some(mut errors) = errors {
                // Otherwise `ssh` stops once the pipe is full.
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut errors, &mut tokio::io::sink()).await;
                });
            }
            return Ok((stream, child));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("ssh did not connect in time".into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Accepts paired machines, for as long as the settings say so.
#[derive(Default)]
pub struct Listener {
    /// Dropping one closes the address and every connection accepted there.
    open: BTreeMap<SocketAddr, JoinSet<()>>,
    /// Addresses whose problem is already in the log.
    failed: BTreeSet<SocketAddr>,
}

impl Listener {
    /// Follows the settings and this machine's networks, and returns where it listens.
    pub async fn update(&mut self, shared: &Arc<Shared>, settings: &Settings) -> Vec<SocketAddr> {
        let mut wanted: Vec<SocketAddr> = Vec::new();
        if settings.accept_peers {
            // SSH tunnels end at the loopback interface.
            wanted = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()]
                .into_iter()
                .chain(private_addresses())
                .map(|ip| SocketAddr::new(ip, settings.peer_port))
                .collect();
        }
        self.open.retain(|address, _| wanted.contains(address));
        self.failed.retain(|address| wanted.contains(address));
        for address in wanted {
            if self.open.contains_key(&address) {
                continue;
            }
            match TcpListener::bind(address).await {
                Ok(listener) => {
                    let mut task = JoinSet::new();
                    task.spawn(accept(listener, shared.clone()));
                    self.open.insert(address, task);
                    self.failed.remove(&address);
                }
                Err(error) => {
                    if self.failed.insert(address) {
                        note(format!("cannot accept machines on {address}: {error}"));
                    }
                }
            }
        }
        self.open.keys().copied().collect()
    }
}

async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    let mut connections: JoinSet<()> = JoinSet::new();
    let mut from: HashMap<tokio::task::Id, IpAddr> = HashMap::new();
    loop {
        tokio::select! {
            Some(ended) = connections.join_next_with_id() => {
                from.remove(&match ended {
                    Ok((id, ())) => id,
                    Err(error) => error.id(),
                });
            }
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let same = from.values().filter(|ip| **ip == peer.ip()).count();
                    // Every SSH tunnel seems to come from this machine.
                    let crowded = same >= MAX_FROM_ONE && !peer.ip().is_loopback();
                    if from.len() >= MAX_CONNECTIONS || crowded || (!peer.ip().is_loopback() && !is_private(peer.ip())) {
                        continue;
                    }
                    let task = connections.spawn(serve(stream, shared.clone(), peer.ip()));
                    from.insert(task.id(), peer.ip());
                }
                Err(error) => {
                    note(format!("cannot accept a machine: {error}"));
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
}

async fn serve(stream: TcpStream, shared: Arc<Shared>, source: IpAddr) {
    if !on_tailnet(source).await {
        return;
    }
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_REQUEST_BYTES))
        .max_frame_size(Some(MAX_REQUEST_BYTES));
    let greeting = tokio_tungstenite::accept_async_with_config(stream, Some(config));
    if let Ok(Ok(socket)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, greeting).await {
        server::session(Wire::over(socket), shared, Origin::Remote(source)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dual_stack_uses_a_fallback_only_on_failure_or_delay() {
        let result = first_route(async { Ok(1) }, async { panic!("unnecessary dial") }).await;
        assert_eq!(result, Ok(1));
        let result = first_route(async { Err("offline".into()) }, async { Ok(2) }).await;
        assert_eq!(result, Ok(2));
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            first_route(std::future::pending(), async { Ok(3) }),
        )
        .await
        .unwrap();
        assert_eq!(result, Ok(3));
    }

    #[test]
    fn addresses_are_read_and_written() {
        for (text, expected) in [
            ("100.64.0.7", "100.64.0.7:47410"),
            ("192.168.1.5:9000", "192.168.1.5:9000"),
            ("fd7a:115c:a1e0::1", "[fd7a:115c:a1e0::1]:47410"),
            ("[fd7a:115c:a1e0::1]:9000", "[fd7a:115c:a1e0::1]:9000"),
            ("laptop.tail1234.ts.net", "laptop.tail1234.ts.net:47410"),
            ("ssh://sam@box", "ssh://sam@box/47410"),
            ("ssh://sam@box:2222/9000", "ssh://sam@box:2222/9000"),
        ] {
            let address: Address = text.parse().unwrap();
            assert_eq!(address.to_string(), expected);
            assert_eq!(expected.parse::<Address>().unwrap(), address);
        }
        for text in [
            "",
            "http://box",
            "box:0",
            "box:port",
            "a b",
            "ssh://-oProxyCommand=x",
            "ssh://sam@-box",
            "ssh://sam@box/x",
        ] {
            assert!(text.parse::<Address>().is_err(), "{text}");
        }
    }

    #[test]
    fn only_private_networks_are_used() {
        for ip in ["100.64.0.1", "fd7a:115c:a1e0::1"] {
            assert!(is_private(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "192.168.1.1",
            "127.0.0.1",
            "8.8.8.8",
            "100.63.0.1",
            "100.128.0.1",
            "169.254.0.1",
            "::",
            "::1",
            "2001:4860::1",
        ] {
            assert!(!is_private(ip.parse().unwrap()), "{ip}");
        }
    }

    #[tokio::test]
    async fn a_public_address_is_not_dialed() {
        let error = dial(&"8.8.8.8".parse().unwrap()).await.err().unwrap();
        assert!(error.contains("outside Tailscale"), "{error}");
    }
}

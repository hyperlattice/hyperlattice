use crate::hosts;
use crate::paths::Paths;
use clap::{Args, Subcommand};
use eyre::{Result, bail};
use hl_core::{
    NodeId, NodeName, NodeStatus, PlacementConstraints, SessionId, place_node, placement_score,
};
use hl_engine::live::LiveOptions;
use hl_engine::remote::{self, DaemonFile, DaemonPeer, EngineServerFrame, ListenOptions};
use serde_json::json;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Debug, Default, Args)]
pub struct PlacementOptions {
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    #[arg(long)]
    pub os: Option<String>,
    #[arg(long)]
    pub arch: Option<String>,
    #[arg(long)]
    pub repository: Option<String>,
    #[arg(long)]
    pub provider: Option<String>,
}

impl PlacementOptions {
    fn constraints(&self) -> PlacementConstraints {
        PlacementConstraints {
            tags: self.tags.clone(),
            os: self.os.clone(),
            arch: self.arch.clone(),
            repository: self.repository.clone(),
            provider: self.provider.clone(),
        }
    }

    pub fn is_default(&self) -> bool {
        self.tags.is_empty()
            && self.os.is_none()
            && self.arch.is_none()
            && self.repository.is_none()
            && self.provider.is_none()
    }
}

pub struct PlacementChoice {
    pub node: NodeId,
    pub name: String,
    pub endpoint: String,
    pub score: u64,
    pub local: bool,
}

#[derive(Debug, Subcommand)]
pub enum PeerCommand {
    #[command(about = "Register a federated remote daemon peer")]
    Add {
        name: String,
        endpoint: Option<String>,
        #[arg(long)]
        token: Option<String>,
        #[arg(long)]
        force: bool,
    },
    #[command(visible_alias = "list", about = "List federated remote daemon peers")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "List session summaries reported by federated peers")]
    Sessions {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove a federated remote daemon peer")]
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    #[command(about = "Run the distributed Hyperlattice daemon in the foreground")]
    Run {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(
            long,
            help = "Allow listening on a non-loopback address with a clear-text token"
        )]
        insecure_listen: bool,
        #[arg(long, default_value_t = remote::DEFAULT_REMOTE_ENGINE_PORT)]
        port: u16,
        #[arg(long)]
        node_name: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long, help = "Mux endpoint proxied through this daemon's unified port")]
        mux_proxy: Option<String>,
        #[arg(long, hide = true)]
        adopt: bool,
    },
    #[command(about = "Start the distributed Hyperlattice daemon in the background")]
    Start {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(
            long,
            help = "Allow listening on a non-loopback address with a clear-text token"
        )]
        insecure_listen: bool,
        #[arg(long, default_value_t = remote::DEFAULT_REMOTE_ENGINE_PORT)]
        port: u16,
        #[arg(long)]
        node_name: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long, help = "Mux endpoint proxied through this daemon's unified port")]
        mux_proxy: Option<String>,
    },
    #[command(about = "Check the distributed Hyperlattice daemon")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print the endpoint and token needed by remote clients")]
    ConnectInfo {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Connect to a local or remote daemon, starting it if needed")]
    Connect {
        #[arg(long, value_name = "HOST")]
        node: Option<String>,
        #[command(flatten)]
        placement: PlacementOptions,
        #[arg(
            long,
            help = "Open this remote session id or unique title after connecting"
        )]
        session: Option<String>,
    },
    #[command(about = "Hand off an idle local session to a federated daemon node")]
    Handoff {
        #[arg(help = "Session UUID or a unique session title")]
        session: String,
        node: String,
        #[arg(long, help = "Wait for the daemon to report the handoff result")]
        wait: bool,
    },
    #[command(about = "Choose the least-loaded daemon node matching placement constraints")]
    Place {
        #[command(flatten)]
        placement: PlacementOptions,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Discover running Hyperlattice daemons on SSH config and Tailscale hosts")]
    Discover {
        #[arg(long, help = "Register discovered daemons as federated peers")]
        add: bool,
        #[arg(long)]
        json: bool,
    },
    #[command(subcommand, about = "Manage federated remote daemon peers")]
    Peer(PeerCommand),
    #[command(about = "Stop the distributed Hyperlattice daemon")]
    Stop,
}

fn daemon_root(paths: &Paths) -> PathBuf {
    paths.data.join("daemon")
}

fn live_options(paths: &Paths, adopt: bool) -> LiveOptions {
    LiveOptions {
        data: paths.data.clone(),
        adopt,
        workspace: None,
        scan_history: true,
        startup_usage: true,
        startup_spend: true,
    }
}

fn read_file(paths: &Paths) -> Result<DaemonFile> {
    remote::read_daemon_file(&daemon_root(paths))
        .ok_or_else(|| eyre::eyre!("Hyperlattice daemon is not running"))
}

pub fn token_for_endpoint(paths: &Paths, endpoint: &str) -> Option<String> {
    let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
    if let Some(token) = remote::read_daemon_file(&daemon_root(paths))
        .filter(|file| {
            file.endpoint
                .strip_prefix("tcp://")
                .unwrap_or(&file.endpoint)
                == address
        })
        .map(|file| file.token)
    {
        return Some(token);
    }
    load_peers(paths)
        .into_iter()
        .find(|peer| {
            peer.endpoint == endpoint
                || peer
                    .endpoint
                    .strip_prefix("tcp://")
                    .unwrap_or(&peer.endpoint)
                    == address
        })
        .map(|peer| peer.token)
}

async fn wait_for_daemon(paths: &Paths, pid: u32) -> Result<DaemonFile> {
    for _ in 0..50 {
        if let Some(file) = remote::read_daemon_file(&daemon_root(paths))
            && file.pid == pid
            && remote::ping_remote(&file.endpoint, &file.token)
                .await
                .is_ok()
        {
            return Ok(file);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!(
        "Hyperlattice daemon did not start; check {}",
        remote::daemon_log(&daemon_root(paths)).display()
    )
}

fn require_loopback_or_insecure(host: IpAddr, insecure_listen: bool) -> Result<()> {
    if !host.is_loopback() && !insecure_listen {
        bail!(
            "{host} is not a loopback address and the daemon token is sent in clear text; \
             reach it over an ssh tunnel instead, or pass --insecure-listen to bind it anyway"
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn start_detached(
    paths: &Paths,
    host: IpAddr,
    insecure_listen: bool,
    port: u16,
    node_name: Option<&str>,
    tags: &[String],
    mux_proxy: Option<&str>,
    adopt: bool,
) -> Result<u32> {
    let root = daemon_root(paths);
    std::fs::create_dir_all(&root)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(remote::daemon_log(&root))?;
    let err = log.try_clone()?;
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .arg("--config-dir")
        .arg(&paths.config)
        .arg("--data-dir")
        .arg(&paths.data)
        .arg("daemon")
        .arg("run")
        .arg("--host")
        .arg(host.to_string())
        .arg("--port")
        .arg(port.to_string());
    if let Some(node_name) = node_name {
        command.arg("--node-name").arg(node_name);
    }
    for tag in tags {
        command.arg("--tag").arg(tag);
    }
    if let Some(mux_proxy) = mux_proxy {
        command.arg("--mux-proxy").arg(mux_proxy);
    }
    if adopt {
        command.arg("--adopt");
    }
    if insecure_listen {
        command.arg("--insecure-listen");
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(err));
    Ok(command.spawn()?.id())
}

pub fn remote_node_endpoint(paths: &Paths, node: &str) -> String {
    if node.starts_with("ssh://") {
        return node.to_owned();
    }
    if let Some(peer) = load_peers(paths).into_iter().find(|peer| peer.name == node) {
        return peer.endpoint;
    }
    let registered = hosts::load(paths)
        .ok()
        .and_then(|hosts| hosts.get(node).cloned());
    if let Some(host) = registered {
        if let Some(endpoint) = host.engine_endpoint {
            return endpoint;
        }
        let endpoint = host.endpoint;
        let Some(rest) = endpoint.strip_prefix("ssh://") else {
            return endpoint;
        };
        let target = rest.split_once('/').map_or(rest, |(target, _)| target);
        return format!("ssh://{target}");
    }
    format!("ssh://{node}")
}

pub async fn choose_node_endpoint(
    paths: &Paths,
    adopt: bool,
    placement: &PlacementOptions,
) -> Result<PlacementChoice> {
    connect_or_start(paths, adopt).await?;
    let file = read_file(paths)?;
    let constraints = placement.constraints();
    let mut hello = remote::ping_remote(&file.endpoint, &file.token).await?;
    for _ in 0..30 {
        let ready = matches!(
            &hello,
            EngineServerFrame::HelloOk {
                capabilities,
                load,
                ..
            } if constraints.provider.as_ref().is_none_or(|provider| {
                capabilities.providers.contains(provider)
                    && load.provider_headroom.contains_key(provider)
            }) && constraints.repository.as_ref().is_none_or(|repository| {
                capabilities.repositories.contains(repository)
            })
        );
        if ready {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        hello = remote::ping_remote(&file.endpoint, &file.token).await?;
    }
    let EngineServerFrame::HelloOk {
        node,
        node_name,
        capabilities,
        load,
        ..
    } = hello
    else {
        bail!("unexpected Hyperlattice daemon response");
    };
    let mut nodes = vec![NodeStatus {
        node,
        name: NodeName::new(node_name.clone()),
        capabilities,
        load,
        online: true,
    }];
    let mut endpoints = std::collections::HashMap::new();
    endpoints.insert(node, ("local".to_owned(), file.endpoint.clone(), true));

    let peers = load_peers(paths);
    let mut statuses = remote::read_daemon_peer_status(&daemon_root(paths));
    if !peers.is_empty() {
        for _ in 0..30 {
            if peers
                .iter()
                .all(|peer| statuses.iter().any(|status| status.name == peer.name))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            statuses = remote::read_daemon_peer_status(&daemon_root(paths));
        }
    }
    for peer in peers {
        let Some(status) = statuses.iter().find(|status| status.name == peer.name) else {
            continue;
        };
        let (Some(node), Some(capabilities), Some(load)) = (
            status.node,
            status.capabilities.clone(),
            status.load.clone(),
        ) else {
            continue;
        };
        if !status.connected {
            continue;
        }
        let name = status
            .node_name
            .clone()
            .unwrap_or_else(|| peer.name.clone());
        nodes.push(NodeStatus {
            node,
            name: NodeName::new(name.clone()),
            capabilities,
            load,
            online: true,
        });
        endpoints.insert(node, (peer.name.clone(), peer.endpoint.clone(), false));
    }

    let selected = place_node(&nodes, &constraints)
        .ok_or_else(|| eyre::eyre!("no online daemon node satisfies the placement constraints"))?;
    let mut score = placement_score(selected).unwrap_or(0);
    if let Some(provider) = constraints.provider.as_deref() {
        let headroom = selected
            .load
            .provider_headroom
            .get(provider)
            .copied()
            .unwrap_or(0.0);
        score = score.saturating_add(((100.0 - headroom).clamp(0.0, 100.0) * 100.0) as u64);
    }
    let (configured_name, endpoint, local) = endpoints
        .get(&selected.node)
        .cloned()
        .ok_or_else(|| eyre::eyre!("selected daemon node has no endpoint"))?;
    Ok(PlacementChoice {
        node: selected.node,
        name: if local {
            selected.name.to_string()
        } else {
            configured_name
        },
        endpoint,
        score,
        local,
    })
}

pub async fn connect_or_start(paths: &Paths, adopt: bool) -> Result<String> {
    if let Ok(file) = read_file(paths)
        && remote::ping_remote(&file.endpoint, &file.token)
            .await
            .is_ok()
    {
        return Ok(file.endpoint);
    }
    let pid = start_detached(
        paths,
        IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        false,
        remote::DEFAULT_REMOTE_ENGINE_PORT,
        None,
        &[],
        None,
        adopt,
    )?;
    Ok(wait_for_daemon(paths, pid).await?.endpoint)
}

#[derive(Clone, Debug)]
struct DiscoveredPeer {
    name: String,
    endpoint: String,
    token: String,
    node: NodeId,
    node_name: String,
    sessions: usize,
    active_turns: usize,
    providers: Vec<String>,
}

fn ssh_config_hostnames(input: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in input.lines() {
        let line = line.split_once('#').map_or(line, |(line, _)| line).trim();
        let mut parts = line.split_whitespace();
        if !parts
            .next()
            .is_some_and(|keyword| keyword.eq_ignore_ascii_case("host"))
        {
            continue;
        }
        for pattern in parts {
            if pattern.contains('*')
                || pattern.contains('?')
                || pattern.starts_with('!')
                || !valid_peer_name(pattern)
            {
                continue;
            }
            hosts.push(pattern.to_owned());
        }
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

fn discovered_ssh_hosts() -> Vec<String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Vec::new();
    };
    std::fs::read_to_string(PathBuf::from(home).join(".ssh/config"))
        .map(|config| ssh_config_hostnames(&config))
        .unwrap_or_default()
}

fn tailscale_dns_names(status: &str) -> Vec<String> {
    let Ok(status) = serde_json::from_str::<serde_json::Value>(status) else {
        return Vec::new();
    };
    let mut names: Vec<String> = status
        .get("Peer")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flat_map(|peers| peers.values())
        .filter(|peer| peer.get("Online").and_then(serde_json::Value::as_bool) != Some(false))
        .filter_map(|peer| {
            let host = peer.get("HostName").and_then(serde_json::Value::as_str);
            let dns = peer.get("DNSName").and_then(serde_json::Value::as_str);
            host.filter(|name| !name.is_empty()).or(dns)
        })
        .map(|name| name.trim_end_matches('.').to_owned())
        .filter(|name| valid_peer_name(name))
        .collect();
    names.sort();
    names.dedup();
    names
}

async fn discovered_tailscale_hosts() -> Vec<String> {
    let Ok(output) = tokio::process::Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .await
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8(output.stdout)
        .map(|status| tailscale_dns_names(&status))
        .unwrap_or_default()
}

async fn discovered_daemon_hosts() -> Vec<String> {
    let mut hosts = discovered_ssh_hosts();
    hosts.extend(discovered_tailscale_hosts().await);
    hosts.sort();
    hosts.dedup();
    hosts
}

fn discovered_ssh_endpoint(endpoint: &str, advertised: &str) -> String {
    let address = advertised.strip_prefix("tcp://").unwrap_or(advertised);
    let remote = address
        .parse::<std::net::SocketAddr>()
        .map(|mut socket| {
            if socket.ip().is_unspecified() {
                socket.set_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
            }
            socket.to_string()
        })
        .unwrap_or_else(|_| address.to_owned());
    let Some(rest) = endpoint.strip_prefix("ssh://") else {
        return endpoint.to_owned();
    };
    let target = rest.split_once('/').map_or(rest, |(target, _)| target);
    format!("ssh://{target}/{remote}")
}

async fn probe_ssh_daemon(name: String) -> Option<DiscoveredPeer> {
    let connect_endpoint = format!("ssh://{name}");
    let discovered = remote::discover_ssh_daemon(&connect_endpoint).await.ok()?;
    let endpoint = discovered_ssh_endpoint(&connect_endpoint, &discovered.endpoint);
    let token = discovered.token;
    let hello = remote::ping_remote(&endpoint, &token).await.ok()?;
    let EngineServerFrame::HelloOk {
        node,
        node_name,
        capabilities,
        load,
        ..
    } = hello
    else {
        return None;
    };
    Some(DiscoveredPeer {
        name,
        endpoint,
        token,
        node,
        node_name,
        sessions: load.sessions,
        active_turns: load.active_turns,
        providers: capabilities.providers,
    })
}

async fn discover_ssh_daemons(paths: &Paths, add: bool, json_output: bool) -> Result<()> {
    use futures_util::StreamExt as _;

    let hosts = discovered_daemon_hosts().await;
    if hosts.is_empty() {
        println!("no SSH host aliases or online Tailscale peers found");
        return Ok(());
    }
    let mut discovered: Vec<_> =
        futures_util::stream::iter(hosts.into_iter().map(probe_ssh_daemon))
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .flatten()
            .collect();
    discovered.sort_by(|a, b| a.name.cmp(&b.name));
    let mut peers = load_peers(paths);
    let existing: std::collections::HashSet<_> =
        peers.iter().map(|peer| peer.name.clone()).collect();
    let mut added = 0_usize;
    if add {
        for peer in &discovered {
            if existing.contains(&peer.name) {
                continue;
            }
            peers.push(DaemonPeer {
                name: peer.name.clone(),
                endpoint: peer.endpoint.clone(),
                token: peer.token.clone(),
            });
            added += 1;
        }
        peers.sort_by(|a, b| a.name.cmp(&b.name));
        if added > 0 {
            save_peers(paths, &peers)?;
        }
    }
    if json_output {
        let output: Vec<_> = discovered
            .iter()
            .map(|peer| {
                json!({
                    "name": peer.name,
                    "endpoint": peer.endpoint,
                    "node": peer.node,
                    "node_name": peer.node_name,
                    "sessions": peer.sessions,
                    "active_turns": peer.active_turns,
                    "providers": peer.providers,
                    "registered": existing.contains(&peer.name) || add,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!("NAME	ENDPOINT	NODE	SESSIONS	ACTIVE	PROVIDERS");
        for peer in &discovered {
            println!(
                "{}	{}	{}	{}	{}	{}",
                peer.name,
                peer.endpoint,
                peer.node_name,
                peer.sessions,
                peer.active_turns,
                peer.providers.join(",")
            );
        }
        if discovered.is_empty() {
            println!("no running Hyperlattice daemons discovered");
        }
        if add {
            println!("added {added} daemon peers");
        }
    }
    Ok(())
}

fn valid_peer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn load_peers(paths: &Paths) -> Vec<DaemonPeer> {
    remote::read_daemon_peers(&daemon_root(paths))
}

pub fn peer_mux_endpoints(paths: &Paths, name: &str) -> Option<(String, Option<String>)> {
    let endpoint = load_peers(paths)
        .into_iter()
        .find(|peer| peer.name == name)?
        .endpoint;
    let rest = endpoint.strip_prefix("ssh://")?;
    let path = rest
        .split_once('/')
        .map(|(_, path)| path.trim_start_matches('/'));
    let has_explicit_remote = path.is_some_and(|path| !path.is_empty());
    let unified = if has_explicit_remote {
        endpoint.clone()
    } else {
        format!(
            "{}/{}",
            endpoint.trim_end_matches('/'),
            remote::default_ssh_remote()
        )
    };
    let target = rest.split_once('/').map_or(rest, |(target, _)| target);
    let fallback = if has_explicit_remote {
        format!("ssh://{target}")
    } else {
        endpoint
    };
    Some((unified, Some(fallback)))
}

fn save_peers(paths: &Paths, peers: &[DaemonPeer]) -> Result<()> {
    std::fs::create_dir_all(daemon_root(paths))?;
    remote::write_daemon_peers(&daemon_root(paths), peers)
}

async fn run_peer(paths: &Paths, command: PeerCommand) -> Result<()> {
    match command {
        PeerCommand::Add {
            name,
            endpoint,
            token,
            force,
        } => {
            if !valid_peer_name(&name) {
                bail!("peer names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            let endpoint = endpoint.unwrap_or_else(|| remote_node_endpoint(paths, &name));
            let mut endpoint = if endpoint.starts_with("ssh://") || endpoint.contains(':') {
                endpoint
            } else {
                remote_node_endpoint(paths, &endpoint)
            };
            let token = match token {
                Some(token) => token,
                None if endpoint.starts_with("ssh://") => {
                    if let Ok(discovered) = remote::discover_ssh_daemon(&endpoint).await {
                        let discovered_endpoint =
                            discovered_ssh_endpoint(&endpoint, &discovered.endpoint);
                        if remote::ping_remote(&discovered_endpoint, &discovered.token)
                            .await
                            .is_ok()
                        {
                            endpoint = discovered_endpoint;
                            discovered.token
                        } else {
                            remote::ensure_ssh_daemon(&endpoint).await?
                        }
                    } else {
                        remote::ensure_ssh_daemon(&endpoint).await?
                    }
                }
                None => bail!("TCP peers require --token"),
            };
            let mut peers = load_peers(paths);
            if peers.iter().any(|peer| peer.name == name) {
                if !force {
                    bail!("daemon peer already exists: {name}; use --force to replace it");
                }
                peers.retain(|peer| peer.name != name);
            }
            peers.push(DaemonPeer {
                name: name.clone(),
                endpoint,
                token,
            });
            peers.sort_by(|a, b| a.name.cmp(&b.name));
            save_peers(paths, &peers)?;
            println!("added daemon peer {name}");
        }
        PeerCommand::Ls { json } => {
            let peers = load_peers(paths);
            let statuses: std::collections::BTreeMap<_, _> =
                remote::read_daemon_peer_status(&daemon_root(paths))
                    .into_iter()
                    .map(|status| (status.name.clone(), status))
                    .collect();
            if json {
                let peers: Vec<_> = peers
                    .iter()
                    .map(|peer| {
                        let status = statuses.get(&peer.name);
                        json!({
                            "name": peer.name,
                            "endpoint": peer.endpoint,
                            "connected": status.is_some_and(|status| status.connected),
                            "node": status.and_then(|status| status.node),
                            "node_name": status.and_then(|status| status.node_name.as_deref()),
                            "checked": status.map(|status| status.checked),
                            "error": status.and_then(|status| status.error.as_deref()),
                            "capabilities": status.and_then(|status| status.capabilities.as_ref()),
                            "load": status.and_then(|status| status.load.as_ref()),
                            "sessions": status.map(|status| status.sessions.as_slice()).unwrap_or(&[]),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&peers)?);
            } else {
                println!("NAME\tENDPOINT\tSTATE\tNODE\tLOAD\tCAPABILITIES");
                for peer in peers {
                    let status = statuses.get(&peer.name);
                    let state = match status {
                        Some(status) if status.connected => "online",
                        Some(_) => "offline",
                        None => "unknown",
                    };
                    let node = status
                        .and_then(|status| status.node_name.as_deref())
                        .unwrap_or("-");
                    let load = status
                        .and_then(|status| status.load.as_ref())
                        .map(|load| {
                            let cpu = load
                                .cpu_load
                                .map(|cpu| format!(" {:.0}%", cpu * 100.0))
                                .unwrap_or_default();
                            format!(
                                "{} chats {} active{}",
                                load.sessions, load.active_turns, cpu
                            )
                        })
                        .unwrap_or_else(|| "-".into());
                    let capabilities = status
                        .and_then(|status| status.capabilities.as_ref())
                        .map(|capabilities| {
                            let mut parts =
                                vec![format!("{}/{}", capabilities.os, capabilities.arch)];
                            if !capabilities.tags.is_empty() {
                                parts.push(format!("tags:{}", capabilities.tags.join(",")));
                            }
                            if !capabilities.providers.is_empty() {
                                let providers = capabilities
                                    .providers
                                    .iter()
                                    .map(|provider| {
                                        status
                                            .and_then(|status| status.load.as_ref())
                                            .and_then(|load| load.provider_headroom.get(provider))
                                            .map(|headroom| format!("{provider}:{headroom:.0}%"))
                                            .unwrap_or_else(|| provider.clone())
                                    })
                                    .collect::<Vec<_>>()
                                    .join(",");
                                parts.push(format!("providers:{providers}"));
                            }
                            if !capabilities.repositories.is_empty() {
                                parts.push(format!("repos:{}", capabilities.repositories.len()));
                            }
                            parts.join(" ")
                        })
                        .unwrap_or_else(|| "-".into());
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}",
                        peer.name, peer.endpoint, state, node, load, capabilities
                    );
                }
            }
        }
        PeerCommand::Sessions { name, json } => {
            let peers = load_peers(paths);
            let selected: Vec<_> = if let Some(name) = &name {
                if !peers.iter().any(|peer| peer.name == *name) {
                    bail!("daemon peer not found: {name}");
                }
                peers.iter().filter(|peer| peer.name == *name).collect()
            } else {
                peers.iter().collect()
            };
            let statuses: std::collections::BTreeMap<_, _> =
                remote::read_daemon_peer_status(&daemon_root(paths))
                    .into_iter()
                    .map(|status| (status.name.clone(), status))
                    .collect();
            if json {
                let output: Vec<_> = selected
                    .iter()
                    .map(|peer| {
                        let status = statuses.get(&peer.name);
                        json!({
                            "name": peer.name,
                            "endpoint": peer.endpoint,
                            "connected": status.is_some_and(|status| status.connected),
                            "node": status.and_then(|status| status.node),
                            "node_name": status.and_then(|status| status.node_name.as_deref()),
                            "sessions": status.map(|status| status.sessions.as_slice()).unwrap_or(&[]),
                            "error": status.and_then(|status| status.error.as_deref()),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&output)?);
            } else {
                println!("PEER\tSTATUS\tUPDATED\tPROJECT\tTITLE");
                for peer in selected {
                    let Some(status) = statuses.get(&peer.name) else {
                        continue;
                    };
                    for session in &status.sessions {
                        println!(
                            "{}\t{}\t{}\t{}\t{}",
                            peer.name,
                            format!("{:?}", session.status).to_lowercase(),
                            session.updated_at.format("%Y-%m-%d %H:%M"),
                            session.project_name,
                            session.title
                        );
                    }
                }
            }
        }
        PeerCommand::Remove { name } => {
            let mut peers = load_peers(paths);
            let before = peers.len();
            peers.retain(|peer| peer.name != name);
            if peers.len() == before {
                bail!("daemon peer not found: {name}");
            }
            save_peers(paths, &peers)?;
            println!("removed daemon peer {name}");
        }
    }
    Ok(())
}

async fn resolve_daemon_session(endpoint: &str, token: &str, selector: &str) -> Result<SessionId> {
    if let Ok(session) = selector.parse::<SessionId>() {
        return Ok(session);
    }
    let hello = remote::ping_remote(endpoint, token).await?;
    let EngineServerFrame::HelloOk { sessions, .. } = hello else {
        bail!("unexpected Hyperlattice daemon response");
    };
    if matches!(selector, "last" | "@last") {
        return sessions
            .first()
            .map(|session| session.session)
            .ok_or_else(|| eyre::eyre!("the daemon has no recent non-archived sessions"));
    }
    let exact: Vec<_> = sessions
        .iter()
        .filter(|session| session.title == selector)
        .collect();
    let insensitive: Vec<_> = sessions
        .iter()
        .filter(|session| session.title.eq_ignore_ascii_case(selector))
        .collect();
    let partial: Vec<_> = sessions
        .iter()
        .filter(|session| {
            session
                .title
                .to_ascii_lowercase()
                .contains(&selector.to_ascii_lowercase())
        })
        .collect();
    let matches = if !exact.is_empty() {
        exact
    } else if !insensitive.is_empty() {
        insensitive
    } else {
        partial
    };
    match matches.as_slice() {
        [session] => Ok(session.session),
        [] => bail!(
            "no recent daemon session matches {selector:?}; use `hyperlattice daemon status --json` or a session UUID"
        ),
        many => bail!(
            "session selector {selector:?} is ambiguous ({} matches); use a session UUID",
            many.len()
        ),
    }
}

pub async fn run(paths: &Paths, adopt: bool, command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Run {
            host,
            insecure_listen,
            port,
            node_name,
            tags,
            mux_proxy,
            adopt: adopt_flag,
        } => {
            require_loopback_or_insecure(host, insecure_listen)?;
            println!(
                "running Hyperlattice daemon on {} (data: {})",
                if port == 0 {
                    format!("{host}:0")
                } else {
                    format!("{host}:{port}")
                },
                paths.data.display()
            );
            remote::run_daemon(
                daemon_root(paths),
                ListenOptions { host, port },
                live_options(paths, adopt || adopt_flag),
                node_name,
                tags,
                mux_proxy,
            )
            .await
        }
        DaemonCommand::Start {
            host,
            insecure_listen,
            port,
            node_name,
            tags,
            mux_proxy,
        } => {
            require_loopback_or_insecure(host, insecure_listen)?;
            if let Ok(file) = read_file(paths)
                && remote::ping_remote(&file.endpoint, &file.token)
                    .await
                    .is_ok()
            {
                println!(
                    "Hyperlattice daemon is already running on {}",
                    file.endpoint
                );
                return Ok(());
            }
            let pid = start_detached(
                paths,
                host,
                insecure_listen,
                port,
                node_name.as_deref(),
                &tags,
                mux_proxy.as_deref(),
                adopt,
            )?;
            let file = wait_for_daemon(paths, pid).await?;
            println!(
                "started Hyperlattice daemon pid {} on {} (node {})",
                file.pid, file.endpoint, file.node_name
            );
            Ok(())
        }
        DaemonCommand::Status { json } => {
            let file = read_file(paths)?;
            let peer_status = remote::read_daemon_peer_status(&daemon_root(paths));
            let peers_online = peer_status.iter().filter(|peer| peer.connected).count();
            let peers_total = peer_status.len();
            match remote::ping_remote(&file.endpoint, &file.token).await {
                Ok(EngineServerFrame::HelloOk {
                    node,
                    node_name,
                    latest_seq,
                    protocol,
                    capabilities,
                    load,
                    sessions,
                    ..
                }) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({
                                "online": true,
                                "endpoint": file.endpoint,
                                "node": node,
                                "node_name": node_name,
                                "latest_seq": latest_seq,
                                "protocol": protocol,
                                "pid": file.pid,
                                "version": file.version,
                                "peers_online": peers_online,
                                "peers_total": peers_total,
                                "capabilities": capabilities,
                                "load": load,
                                "sessions": sessions,
                            }))?
                        );
                    } else {
                        let cpu = load
                            .cpu_load
                            .map(|cpu| format!("{:.0}% cpu", cpu * 100.0))
                            .unwrap_or_else(|| "cpu unknown".into());
                        println!(
                            "{}: online on {} ({} events, {} sessions, {} active, {}, {}/{} peers online, pid {}, hyperlattice {})",
                            node_name,
                            file.endpoint,
                            latest_seq,
                            load.sessions,
                            load.active_turns,
                            cpu,
                            peers_online,
                            peers_total,
                            file.pid,
                            file.version
                        );
                    }
                    Ok(())
                }
                Ok(_) => bail!("unexpected Hyperlattice daemon response"),
                Err(error) => bail!("Hyperlattice daemon is not reachable: {error}"),
            }
        }
        DaemonCommand::ConnectInfo { json } => {
            let file = read_file(paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&file)?);
            } else {
                println!("endpoint={}", file.endpoint);
                println!("token={}", file.token);
                println!("node={}", file.node);
                println!("node_name={}", file.node_name);
            }
            Ok(())
        }
        DaemonCommand::Handoff {
            session,
            node,
            wait,
        } => {
            let file = read_file(paths)?;
            let session = resolve_daemon_session(&file.endpoint, &file.token, &session).await?;
            let result = remote::send_remote_command_and_wait(
                &file.endpoint,
                &file.token,
                hl_core::EngineCommand::HandoffSession {
                    session,
                    node: node.clone(),
                },
                wait.then(|| session.to_string()).as_deref(),
                Duration::from_secs(600),
            )
            .await?;
            if wait && let remote::RemoteCommandResult::Notice { text, .. } = result {
                println!("{text}");
            } else {
                println!("handoff of {session} to {node} requested");
            }
            Ok(())
        }
        DaemonCommand::Place { placement, json } => {
            let choice = choose_node_endpoint(paths, adopt, &placement).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "node": choice.node,
                        "name": choice.name,
                        "endpoint": choice.endpoint,
                        "score": choice.score,
                        "local": choice.local,
                    }))?
                );
            } else {
                println!(
                    "{}\t{}\t{}",
                    choice.name,
                    choice.endpoint,
                    if choice.local { "local" } else { "peer" }
                );
            }
            Ok(())
        }
        DaemonCommand::Connect {
            node,
            placement,
            session: _,
        } => {
            let endpoint = if let Some(node) = node {
                if node == "auto" {
                    choose_node_endpoint(paths, adopt, &placement)
                        .await?
                        .endpoint
                } else if placement.is_default() {
                    remote_node_endpoint(paths, &node)
                } else {
                    bail!("placement constraints require --node auto");
                }
            } else {
                connect_or_start(paths, adopt).await?
            };
            println!("{endpoint}");
            Ok(())
        }
        DaemonCommand::Discover { add, json } => discover_ssh_daemons(paths, add, json).await,
        DaemonCommand::Peer(command) => run_peer(paths, command).await,
        DaemonCommand::Stop => {
            let file = read_file(paths)?;
            remote::stop_remote(&file.endpoint, &file.token).await?;
            println!("stopped Hyperlattice daemon pid {}", file.pid);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovered_ssh_endpoints_preserve_advertised_ports() {
        assert_eq!(
            discovered_ssh_endpoint("ssh://builder", "tcp://127.0.0.1:9999"),
            "ssh://builder/127.0.0.1:9999"
        );
        assert_eq!(
            discovered_ssh_endpoint("ssh://builder", "tcp://0.0.0.0:9999"),
            "ssh://builder/127.0.0.1:9999"
        );
    }

    #[test]
    fn tailscale_discovery_uses_online_peer_dns_names() {
        let status = r#"{
            "Peer": {
                "one": {"HostName":"builder","DNSName":"builder.tailnet.ts.net.","Online":true},
                "two": {"DNSName":"offline.tailnet.ts.net.","Online":false},
                "three": {"DNSName":"bad name.tailnet.ts.net.","Online":true}
            }
        }"#;
        assert_eq!(tailscale_dns_names(status), vec!["builder"]);
    }

    #[test]
    fn non_loopback_listen_requires_the_insecure_flag() {
        let public = IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED);
        let error = require_loopback_or_insecure(public, false).unwrap_err();
        assert!(error.to_string().contains("not a loopback address"));
        assert!(require_loopback_or_insecure(public, true).is_ok());
        let v6 = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        assert!(require_loopback_or_insecure(v6, false).is_ok());
    }

    #[test]
    fn ssh_config_discovery_accepts_literal_host_aliases() {
        let hosts = ssh_config_hostnames(
            r#"
            Host builder gpu-1 *.example.com !bastion wild?
                HostName builder.example.com
            # Host ignored
            Host builder duplicate
            Include ~/.ssh/config.d/*
            Host
            Host bad%host
            "#,
        );
        assert_eq!(hosts, vec!["builder", "duplicate", "gpu-1"]);
    }

    #[test]
    fn daemon_peers_provide_unified_mux_endpoints() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "ssh://builder".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            peer_mux_endpoints(&paths, "builder"),
            Some((
                "ssh://builder/127.0.0.1:7412".to_owned(),
                Some("ssh://builder".to_owned())
            ))
        );
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "ssh://builder/10.0.0.2:9999".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            peer_mux_endpoints(&paths, "builder"),
            Some((
                "ssh://builder/10.0.0.2:9999".to_owned(),
                Some("ssh://builder".to_owned())
            ))
        );
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "tcp://builder:7412".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(peer_mux_endpoints(&paths, "builder"), None);
    }

    #[test]
    fn remote_node_endpoint_accepts_bare_and_registered_ssh_hosts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        assert_eq!(remote_node_endpoint(&paths, "builder"), "ssh://builder");
        remote::write_daemon_peers(
            &paths.data.join("daemon"),
            &[remote::DaemonPeer {
                name: "builder".into(),
                endpoint: "tcp://builder.example.com:7412".into(),
                token: "token".into(),
            }],
        )
        .unwrap();
        assert_eq!(
            remote_node_endpoint(&paths, "builder"),
            "tcp://builder.example.com:7412"
        );
        assert_eq!(
            token_for_endpoint(&paths, "tcp://builder.example.com:7412").as_deref(),
            Some("token")
        );
        remote::write_daemon_peers(&paths.data.join("daemon"), &[]).unwrap();
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_string_pretty(&vec![hosts::RemoteHost {
                name: "builder".into(),
                endpoint: "ssh://user@example.com/127.0.0.1:7411".into(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: Some("ssh://user@example.com/127.0.0.1:9999".into()),
            }])
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            remote_node_endpoint(&paths, "builder"),
            "ssh://user@example.com/127.0.0.1:9999"
        );
        assert_eq!(
            remote_node_endpoint(&paths, "ssh://user@example.com/127.0.0.1:9999"),
            "ssh://user@example.com/127.0.0.1:9999"
        );
    }

    #[test]
    fn daemon_command_help_names_are_stable() {
        use clap::CommandFactory;
        #[derive(clap::Parser)]
        struct TestArgs {
            #[command(subcommand)]
            command: DaemonCommand,
        }
        let help = format!("{:?}", TestArgs::command());
        assert!(help.contains("connect-info"));
    }
}

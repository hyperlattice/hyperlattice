use crate::hosts;
use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail};
use hl_engine::live::LiveOptions;
use hl_engine::remote::{self, DaemonFile, DaemonPeer, EngineServerFrame, ListenOptions};
use serde_json::json;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Subcommand)]
pub enum PeerCommand {
    #[command(about = "Register a federated remote daemon peer")]
    Add {
        name: String,
        endpoint: Option<String>,
        #[arg(long)]
        token: Option<String>,
    },
    #[command(visible_alias = "list", about = "List federated remote daemon peers")]
    Ls {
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
        #[arg(long, default_value_t = remote::DEFAULT_REMOTE_ENGINE_PORT)]
        port: u16,
        #[arg(long)]
        node_name: Option<String>,
        #[arg(long, hide = true)]
        adopt: bool,
    },
    #[command(about = "Start the distributed Hyperlattice daemon in the background")]
    Start {
        #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
        host: IpAddr,
        #[arg(long, default_value_t = remote::DEFAULT_REMOTE_ENGINE_PORT)]
        port: u16,
        #[arg(long)]
        node_name: Option<String>,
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
    remote::read_daemon_file(&daemon_root(paths))
        .filter(|file| {
            file.endpoint
                .strip_prefix("tcp://")
                .unwrap_or(&file.endpoint)
                == address
        })
        .map(|file| file.token)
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

fn start_detached(
    paths: &Paths,
    host: IpAddr,
    port: u16,
    node_name: Option<&str>,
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
    if adopt {
        command.arg("--adopt");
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
        remote::DEFAULT_REMOTE_ENGINE_PORT,
        None,
        adopt,
    )?;
    Ok(wait_for_daemon(paths, pid).await?.endpoint)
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
        } => {
            if !valid_peer_name(&name) {
                bail!("peer names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            let endpoint = endpoint.unwrap_or_else(|| remote_node_endpoint(paths, &name));
            let endpoint = if endpoint.starts_with("ssh://") || endpoint.contains(':') {
                endpoint
            } else {
                remote_node_endpoint(paths, &endpoint)
            };
            let token = match token {
                Some(token) => token,
                None if endpoint.starts_with("ssh://") => {
                    remote::ensure_ssh_daemon(&endpoint).await?
                }
                None => bail!("TCP peers require --token"),
            };
            let mut peers = load_peers(paths);
            if peers.iter().any(|peer| peer.name == name) {
                bail!("daemon peer already exists: {name}");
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
            if json {
                let peers: Vec<_> = peers
                    .iter()
                    .map(|peer| {
                        json!({
                            "name": peer.name,
                            "endpoint": peer.endpoint,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&peers)?);
            } else {
                println!("NAME\tENDPOINT");
                for peer in peers {
                    println!("{}\t{}", peer.name, peer.endpoint);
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

pub async fn run(paths: &Paths, adopt: bool, command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Run {
            host,
            port,
            node_name,
            adopt: adopt_flag,
        } => {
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
            )
            .await
        }
        DaemonCommand::Start {
            host,
            port,
            node_name,
        } => {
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
            let pid = start_detached(paths, host, port, node_name.as_deref(), adopt)?;
            let file = wait_for_daemon(paths, pid).await?;
            println!(
                "started Hyperlattice daemon pid {} on {} (node {})",
                file.pid, file.endpoint, file.node_name
            );
            Ok(())
        }
        DaemonCommand::Status { json } => {
            let file = read_file(paths)?;
            match remote::ping_remote(&file.endpoint, &file.token).await {
                Ok(EngineServerFrame::HelloOk {
                    node,
                    node_name,
                    latest_seq,
                    protocol,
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
                            }))?
                        );
                    } else {
                        println!(
                            "{}: online on {} ({} events, pid {}, hyperlattice {})",
                            node_name, file.endpoint, latest_seq, file.pid, file.version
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
        DaemonCommand::Connect { node } => {
            let endpoint = if let Some(node) = node {
                remote_node_endpoint(paths, &node)
            } else {
                connect_or_start(paths, adopt).await?
            };
            println!("{endpoint}");
            Ok(())
        }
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
    fn remote_node_endpoint_accepts_bare_and_registered_ssh_hosts() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        assert_eq!(remote_node_endpoint(&paths, "builder"), "ssh://builder");
        std::fs::write(
            paths.config.join("hosts.json"),
            serde_json::to_string_pretty(&vec![hosts::RemoteHost {
                name: "builder".into(),
                endpoint: "ssh://user@example.com/127.0.0.1:7411".into(),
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

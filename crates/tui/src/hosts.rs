use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use hl_mux::client::MuxClient;
use hl_mux::model::NodeInfo;
use hl_mux::wire::{Request, Response};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteHost {
    pub name: String,
    pub endpoint: String,
}

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    #[command(about = "Register a named SSH mux host")]
    Add { name: String, endpoint: String },
    #[command(visible_alias = "list", about = "List named SSH mux hosts")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Check a named host's remote mux server")]
    Status { name: String },
    #[command(about = "Remove a named SSH mux host")]
    Remove { name: String },
}

fn hosts_file(paths: &Paths) -> std::path::PathBuf {
    paths.config.join("hosts.json")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn load_path(path: &Path) -> Result<BTreeMap<String, RemoteHost>> {
    let Ok(bytes) = std::fs::read(path) else {
        return Ok(BTreeMap::new());
    };
    let hosts: Vec<RemoteHost> = serde_json::from_slice(&bytes)?;
    Ok(hosts
        .into_iter()
        .map(|host| (host.name.clone(), host))
        .collect())
}

pub fn load(paths: &Paths) -> Result<BTreeMap<String, RemoteHost>> {
    load_path(&hosts_file(paths))
}

fn save(paths: &Paths, hosts: &BTreeMap<String, RemoteHost>) -> Result<()> {
    std::fs::create_dir_all(&paths.config)?;
    let values: Vec<_> = hosts.values().collect();
    let bytes = serde_json::to_vec_pretty(&values)?;
    let tmp = paths.config.join("hosts.json.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, hosts_file(paths))?;
    Ok(())
}

pub fn resolve(paths: &Paths, name: &str) -> Result<String> {
    load(paths)?
        .get(name)
        .map(|host| host.endpoint.clone())
        .ok_or_else(|| eyre!("remote host not found: {name}"))
}

#[derive(Clone, Debug, Serialize)]
pub struct NodeReport {
    pub name: String,
    pub endpoint: String,
    pub online: bool,
    pub node: Option<NodeInfo>,
    pub sessions: Option<usize>,
    pub panes: Option<usize>,
    pub memory_bytes: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
struct NodeTarget {
    index: usize,
    name: String,
    endpoint: Option<String>,
    autostart: bool,
}

async fn probe_node(
    root: std::path::PathBuf,
    target: NodeTarget,
    timeout_duration: Duration,
) -> NodeReport {
    let endpoint_label = target.endpoint.clone().unwrap_or_else(|| "local".into());
    let connect = async {
        match target.endpoint.as_deref() {
            Some(endpoint) if target.autostart => MuxClient::connect_ssh(endpoint).await,
            Some(endpoint) => MuxClient::connect_ssh_existing(endpoint).await,
            None => MuxClient::connect_root(&root, target.autostart).await,
        }
    };
    let client = match tokio::time::timeout(timeout_duration, connect).await {
        Ok(Ok(client)) => client,
        Ok(Err(error)) => {
            return NodeReport {
                name: target.name,
                endpoint: endpoint_label,
                online: false,
                node: None,
                sessions: None,
                panes: None,
                memory_bytes: None,
                rtt_ms: None,
                error: Some(error.to_string()),
            };
        }
        Err(_) => {
            return NodeReport {
                name: target.name,
                endpoint: endpoint_label,
                online: false,
                node: None,
                sessions: None,
                panes: None,
                memory_bytes: None,
                rtt_ms: None,
                error: Some(format!(
                    "timed out after {:.1}s",
                    timeout_duration.as_secs_f64()
                )),
            };
        }
    };
    let started = Instant::now();
    let status =
        tokio::time::timeout(timeout_duration, client.request(Request::ServerStatus)).await;
    let rtt_ms = started.elapsed().as_secs_f64() * 1000.0;
    match status {
        Ok(Ok(Response::ServerStatus(status))) => NodeReport {
            name: target.name,
            endpoint: status.endpoint,
            online: true,
            node: status.node,
            sessions: Some(status.sessions),
            panes: Some(status.panes),
            memory_bytes: status.memory_bytes,
            rtt_ms: Some(rtt_ms),
            error: None,
        },
        Ok(Ok(_)) => NodeReport {
            name: target.name,
            endpoint: endpoint_label,
            online: false,
            node: None,
            sessions: None,
            panes: None,
            memory_bytes: None,
            rtt_ms: Some(rtt_ms),
            error: Some("unexpected mux response".into()),
        },
        Ok(Err(error)) => NodeReport {
            name: target.name,
            endpoint: endpoint_label,
            online: false,
            node: None,
            sessions: None,
            panes: None,
            memory_bytes: None,
            rtt_ms: Some(rtt_ms),
            error: Some(error.to_string()),
        },
        Err(_) => NodeReport {
            name: target.name,
            endpoint: endpoint_label,
            online: false,
            node: None,
            sessions: None,
            panes: None,
            memory_bytes: None,
            rtt_ms: Some(rtt_ms),
            error: Some(format!(
                "timed out after {:.1}s",
                timeout_duration.as_secs_f64()
            )),
        },
    }
}

pub fn parse_nodes_timeout(value: &str) -> Result<Duration> {
    let (number, scale) = if let Some(number) = value.strip_suffix("ms") {
        (number, 1)
    } else if let Some(number) = value.strip_suffix('s') {
        (number, 1_000)
    } else if let Some(number) = value.strip_suffix('m') {
        (number, 60_000)
    } else {
        (value, 1_000)
    };
    let number: f64 = number
        .parse()
        .map_err(|_| eyre!("invalid duration: {value}"))?;
    if !number.is_finite() || number <= 0.0 {
        bail!("duration must be positive");
    }
    Ok(Duration::from_secs_f64(number * f64::from(scale) / 1000.0))
}

fn memory_text(bytes: Option<u64>) -> String {
    bytes.map_or_else(
        || "-".into(),
        |bytes| format!("{:.1}MiB", bytes as f64 / 1024.0 / 1024.0),
    )
}

fn node_text(report: &NodeReport) -> String {
    report.node.as_ref().map_or_else(
        || "-".into(),
        |node| format!("{}#{}", node.name, node.id.short()),
    )
}

fn platform_text(report: &NodeReport) -> String {
    report
        .node
        .as_ref()
        .map_or_else(|| "-".into(), |node| format!("{}/{}", node.os, node.arch))
}

pub async fn nodes(
    paths: &Paths,
    json: bool,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
) -> Result<Vec<NodeReport>> {
    let jobs = jobs.clamp(1, 64);
    let mut targets = vec![NodeTarget {
        index: 0,
        name: "local".into(),
        endpoint: None,
        autostart,
    }];
    targets.extend(
        load(paths)?
            .into_values()
            .enumerate()
            .map(|(offset, host)| NodeTarget {
                index: offset + 1,
                name: host.name,
                endpoint: Some(host.endpoint),
                autostart,
            }),
    );
    let root = paths.data.join("mux");
    let semaphore = Arc::new(tokio::sync::Semaphore::new(jobs));
    let mut tasks = tokio::task::JoinSet::new();
    for target in targets {
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| eyre!("node probe scheduler closed"))?;
        let root = root.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let index = target.index;
            (index, probe_node(root, target, timeout).await)
        });
    }
    let mut reports = Vec::new();
    while let Some(result) = tasks.join_next().await {
        reports.push(result?);
    }
    reports.sort_by_key(|(index, _)| *index);
    let reports: Vec<_> = reports.into_iter().map(|(_, report)| report).collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
    } else {
        println!("NAME\tSTATUS\tNODE\tPLATFORM\tSESSIONS\tPANES\tMEMORY\tRTT\tENDPOINT");
        for report in &reports {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                report.name,
                if report.online { "online" } else { "offline" },
                node_text(report),
                platform_text(report),
                report
                    .sessions
                    .map_or_else(|| "-".into(), |n| n.to_string()),
                report.panes.map_or_else(|| "-".into(), |n| n.to_string()),
                memory_text(report.memory_bytes),
                report
                    .rtt_ms
                    .map_or_else(|| "-".into(), |rtt| format!("{rtt:.1}ms")),
                report.endpoint,
            );
            if let Some(error) = &report.error {
                println!("  error: {error}");
            }
        }
    }
    Ok(reports)
}

pub async fn run(paths: &Paths, command: HostsCommand) -> Result<()> {
    match command {
        HostsCommand::Add { name, endpoint } => {
            if !valid_name(&name) {
                bail!("host names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            hl_mux::client::validate_ssh_endpoint(&endpoint)?;
            let mut hosts = load(paths)?;
            if hosts.contains_key(&name) {
                bail!("remote host already exists: {name}");
            }
            hosts.insert(
                name.clone(),
                RemoteHost {
                    name: name.clone(),
                    endpoint,
                },
            );
            save(paths, &hosts)?;
            println!("added {name}");
        }
        HostsCommand::Ls { json } => {
            let hosts: Vec<_> = load(paths)?.into_values().collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&hosts)?);
            } else {
                println!("NAME\tENDPOINT");
                for host in hosts {
                    println!("{}\t{}", host.name, host.endpoint);
                }
            }
        }
        HostsCommand::Status { name } => {
            let endpoint = resolve(paths, &name)?;
            let client = MuxClient::connect_ssh_existing(&endpoint).await?;
            let Response::ServerStatus(status) = client.request(Request::ServerStatus).await?
            else {
                bail!("unexpected remote mux response");
            };
            println!(
                "{name}: online ({} sessions, {} panes, hyperlattice-mux {})",
                status.sessions, status.panes, status.version
            );
        }
        HostsCommand::Remove { name } => {
            let mut hosts = load(paths)?;
            if hosts.remove(&name).is_none() {
                bail!("remote host not found: {name}");
            }
            save(paths, &hosts)?;
            println!("removed {name}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trips_owner_only_file() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let mut hosts = BTreeMap::new();
        hosts.insert(
            "builder".to_owned(),
            RemoteHost {
                name: "builder".into(),
                endpoint: "ssh://builder@example.com/127.0.0.1:7411".into(),
            },
        );
        save(&paths, &hosts).unwrap();
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded["builder"].endpoint, hosts["builder"].endpoint);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(hosts_file(&paths))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[tokio::test]
    async fn add_and_remove_registry_entries() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        run(
            &paths,
            HostsCommand::Add {
                name: "builder".into(),
                endpoint: "ssh://builder@example.com:2222/127.0.0.1:7411".into(),
            },
        )
        .await
        .unwrap();
        assert!(
            run(
                &paths,
                HostsCommand::Add {
                    name: "builder".into(),
                    endpoint: "ssh://builder@example.com".into(),
                },
            )
            .await
            .is_err()
        );
        assert_eq!(
            resolve(&paths, "builder").unwrap(),
            "ssh://builder@example.com:2222/127.0.0.1:7411"
        );
        run(
            &paths,
            HostsCommand::Remove {
                name: "builder".into(),
            },
        )
        .await
        .unwrap();
        assert!(resolve(&paths, "builder").is_err());
    }
}

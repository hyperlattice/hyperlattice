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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    #[command(about = "Register a named SSH mux host")]
    Add {
        name: String,
        endpoint: String,
        #[arg(long, help = "Mux token for tcp:// hosts; stored owner-only")]
        token: Option<String>,
    },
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

pub fn resolve(paths: &Paths, name: &str) -> Result<RemoteHost> {
    load(paths)?
        .get(name)
        .cloned()
        .ok_or_else(|| eyre!("remote host not found: {name}"))
}

fn validate_host_endpoint(endpoint: &str) -> Result<()> {
    if endpoint.starts_with("ssh://") {
        return hl_mux::client::validate_ssh_endpoint(endpoint);
    }
    let Some(address) = endpoint.strip_prefix("tcp://") else {
        bail!("host endpoints must use ssh:// or tcp://");
    };
    let valid = !address.is_empty()
        && !address.contains('/')
        && !address.bytes().any(|byte| byte.is_ascii_whitespace())
        && address.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty() && !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
        });
    if !valid {
        bail!("invalid tcp mux endpoint; use tcp://host:port");
    }
    Ok(())
}

pub(crate) async fn connect_remote_host(host: &RemoteHost, autostart: bool) -> Result<MuxClient> {
    if host.endpoint.starts_with("ssh://") {
        return if autostart {
            MuxClient::connect_ssh(&host.endpoint).await
        } else {
            MuxClient::connect_ssh_existing(&host.endpoint).await
        };
    }
    let token = host
        .token
        .clone()
        .or_else(|| std::env::var("HYPERLATTICE_MUX_TOKEN").ok())
        .ok_or_else(|| eyre!("tcp host {} has no mux token", host.name))?;
    MuxClient::connect(&host.endpoint, &token).await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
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
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub probed_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Debug)]
struct NodeTarget {
    index: usize,
    name: String,
    host: Option<RemoteHost>,
    autostart: bool,
}

fn offline_report(
    target: &NodeTarget,
    endpoint: String,
    rtt_ms: Option<f64>,
    error: String,
) -> NodeReport {
    NodeReport {
        name: target.name.clone(),
        endpoint,
        online: false,
        node: None,
        sessions: None,
        panes: None,
        memory_bytes: None,
        rtt_ms,
        error: Some(error),
        cached: false,
        probed_at: Some(chrono::Utc::now()),
    }
}

async fn probe_node(
    root: std::path::PathBuf,
    target: NodeTarget,
    timeout_duration: Duration,
) -> NodeReport {
    let endpoint_label = target
        .host
        .as_ref()
        .map(|host| host.endpoint.clone())
        .unwrap_or_else(|| "local".into());
    let probe = probe_node_inner(root, target.clone(), timeout_duration);
    match tokio::time::timeout(timeout_duration, probe).await {
        Ok(report) => report,
        Err(_) => offline_report(
            &target,
            endpoint_label,
            None,
            format!("timed out after {:.1}s", timeout_duration.as_secs_f64()),
        ),
    }
}

async fn probe_node_inner(
    root: std::path::PathBuf,
    target: NodeTarget,
    timeout_duration: Duration,
) -> NodeReport {
    let endpoint_label = target
        .host
        .as_ref()
        .map(|host| host.endpoint.clone())
        .unwrap_or_else(|| "local".into());
    let connect = async {
        match target.host.as_ref() {
            Some(host) => connect_remote_host(host, target.autostart).await,
            None => MuxClient::connect_root(&root, target.autostart).await,
        }
    };
    let client = match tokio::time::timeout(timeout_duration, connect).await {
        Ok(Ok(client)) => client,
        Ok(Err(error)) => {
            return offline_report(&target, endpoint_label, None, error.to_string());
        }
        Err(_) => {
            return offline_report(
                &target,
                endpoint_label,
                None,
                format!("timed out after {:.1}s", timeout_duration.as_secs_f64()),
            );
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
            cached: false,
            probed_at: Some(chrono::Utc::now()),
        },
        Ok(Ok(_)) => offline_report(
            &target,
            endpoint_label,
            Some(rtt_ms),
            "unexpected mux response".into(),
        ),
        Ok(Err(error)) => offline_report(&target, endpoint_label, Some(rtt_ms), error.to_string()),
        Err(_) => offline_report(
            &target,
            endpoint_label,
            Some(rtt_ms),
            format!("timed out after {:.1}s", timeout_duration.as_secs_f64()),
        ),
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

fn age_text(probed_at: Option<chrono::DateTime<chrono::Utc>>) -> String {
    let Some(probed_at) = probed_at else {
        return "-".into();
    };
    let seconds = (chrono::Utc::now() - probed_at).num_seconds().max(0);
    if seconds < 5 {
        "now".into()
    } else if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

fn print_node_reports(reports: &[NodeReport], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    println!("NAME\tSTATUS\tNODE\tPLATFORM\tSESSIONS\tPANES\tMEMORY\tRTT\tAGE\tENDPOINT");
    for report in reports {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            report.name,
            if report.cached {
                "cached"
            } else if report.online {
                "online"
            } else {
                "offline"
            },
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
            age_text(report.probed_at),
            report.endpoint,
        );
        if let Some(error) = &report.error {
            println!("  error: {error}");
        }
    }
    Ok(())
}

fn node_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("node-cache.json")
}

fn write_node_cache(paths: &Paths, reports: &[NodeReport]) -> Result<()> {
    std::fs::create_dir_all(&paths.data)?;
    let bytes = serde_json::to_vec_pretty(reports)?;
    let tmp = paths.data.join("node-cache.json.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, node_cache_file(paths))?;
    Ok(())
}

fn cached_nodes(paths: &Paths, json: bool) -> Result<Vec<NodeReport>> {
    let bytes = std::fs::read(node_cache_file(paths))
        .map_err(|_| eyre!("no cached node reports; run `hyperlattice nodes` first"))?;
    let mut reports: Vec<NodeReport> = serde_json::from_slice(&bytes)?;
    for report in &mut reports {
        report.cached = true;
    }
    print_node_reports(&reports, json)?;
    Ok(reports)
}

pub async fn nodes(
    paths: &Paths,
    json: bool,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
    cached: bool,
) -> Result<Vec<NodeReport>> {
    if cached {
        return cached_nodes(paths, json);
    }
    let jobs = jobs.clamp(1, 64);
    let mut targets = vec![NodeTarget {
        index: 0,
        name: "local".into(),
        host: None,
        autostart,
    }];
    targets.extend(
        load(paths)?
            .into_values()
            .enumerate()
            .map(|(offset, host)| NodeTarget {
                index: offset + 1,
                name: host.name.clone(),
                host: Some(host),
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
    let _ = write_node_cache(paths, &reports);
    print_node_reports(&reports, json)?;
    Ok(reports)
}

pub async fn run(paths: &Paths, command: HostsCommand) -> Result<()> {
    match command {
        HostsCommand::Add {
            name,
            endpoint,
            token,
        } => {
            if !valid_name(&name) {
                bail!("host names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            validate_host_endpoint(&endpoint)?;
            if endpoint.starts_with("tcp://") && token.as_deref().is_none_or(str::is_empty) {
                bail!("tcp hosts need --token or HYPERLATTICE_MUX_TOKEN");
            }
            let mut hosts = load(paths)?;
            if hosts.contains_key(&name) {
                bail!("remote host already exists: {name}");
            }
            hosts.insert(
                name.clone(),
                RemoteHost {
                    name: name.clone(),
                    endpoint,
                    token: token.filter(|token| !token.is_empty()),
                },
            );
            save(paths, &hosts)?;
            println!("added {name}");
        }
        HostsCommand::Ls { json } => {
            let hosts: Vec<_> = load(paths)?.into_values().collect();
            if json {
                let public: Vec<_> = hosts
                    .iter()
                    .map(|host| {
                        serde_json::json!({
                            "name": host.name,
                            "endpoint": host.endpoint,
                            "transport": if host.endpoint.starts_with("ssh://") { "ssh" } else { "tcp" },
                            "token_configured": host.token.is_some(),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&public)?);
            } else {
                println!("NAME\tENDPOINT");
                for host in hosts {
                    println!("{}\t{}", host.name, host.endpoint);
                }
            }
        }
        HostsCommand::Status { name } => {
            let host = resolve(paths, &name)?;
            let client = connect_remote_host(&host, false).await?;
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
                token: None,
            },
        );
        hosts.insert(
            "tailscale-builder".to_owned(),
            RemoteHost {
                name: "tailscale-builder".into(),
                endpoint: "tcp://100.64.0.2:7411".into(),
                token: Some("secret-token".into()),
            },
        );
        save(&paths, &hosts).unwrap();
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded["builder"].endpoint, hosts["builder"].endpoint);
        assert_eq!(
            loaded["tailscale-builder"].token.as_deref(),
            Some("secret-token")
        );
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
                token: None,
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
                    token: None,
                },
            )
            .await
            .is_err()
        );
        assert_eq!(
            resolve(&paths, "builder").unwrap().endpoint,
            "ssh://builder@example.com:2222/127.0.0.1:7411"
        );
        assert!(
            run(
                &paths,
                HostsCommand::Add {
                    name: "tailnet".into(),
                    endpoint: "tcp://100.64.0.2:7411".into(),
                    token: None,
                },
            )
            .await
            .is_err()
        );
        run(
            &paths,
            HostsCommand::Add {
                name: "tailnet".into(),
                endpoint: "tcp://100.64.0.2:7411".into(),
                token: Some("secret-token".into()),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            resolve(&paths, "tailnet").unwrap().token.as_deref(),
            Some("secret-token")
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

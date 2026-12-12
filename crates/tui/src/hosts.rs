pub use crate::node_config::NodeSource;
use crate::node_config::{
    ConfiguredNode, DEFAULT_TAILSCALE_PORT, DeclaredNodeCapabilities, DiscoveryConfig,
    NODES_FILE_NAME, NODES_FILE_TEMPLATE, NodeAuthMethod, NodesFile, effective_auth,
    parse_nodes_file, valid_node_name, validate_endpoint,
};
use crate::paths::Paths;
use clap::Subcommand;
use compact_str::CompactString;
use eyre::{Result, bail, eyre};
use hl_mux::client::MuxClient;
use hl_mux::model::{NodeInfo, SessionInfo};
#[cfg(test)]
use hl_mux::wire::SpawnRequest;
use hl_mux::wire::{Request, Response};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteHost {
    pub name: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub tailscale: bool,
}

#[derive(Debug, Subcommand)]
pub enum HostsCommand {
    #[command(about = "Register a named SSH or TCP mux host")]
    Add {
        name: String,
        endpoint: String,
        #[arg(long, help = "Mux token for tcp:// hosts; stored owner-only")]
        token: Option<String>,
        #[arg(
            long,
            help = "Allow tokenless tcp:// access through the peer's Tailscale whois authentication"
        )]
        tailscale: bool,
    },
    #[command(visible_alias = "list", about = "List named SSH or TCP mux hosts")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Check a named host's remote mux server")]
    Status { name: String },
    #[command(about = "Remove a named SSH or TCP mux host")]
    Remove { name: String },
    #[command(about = "Attach this terminal to a session on a named remote node")]
    Attach {
        name: String,
        session: Option<String>,
    },
    #[command(about = "List mux sessions across the local and named remote nodes")]
    Sessions {
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = "3s", help = "Per-node connect/list timeout")]
        timeout: String,
        #[arg(
            long,
            default_value_t = 16,
            help = "Maximum concurrent node session probes (1-64)"
        )]
        jobs: usize,
        #[arg(long, help = "Do not start missing mux servers")]
        no_autostart: bool,
        #[arg(long, help = "Print the last cached federated session topology")]
        cached: bool,
        #[arg(long, help = "Continuously refresh the live session table")]
        watch: bool,
    },
    #[command(about = "Discover Tailscale peers that may run mux daemons")]
    Discover {
        #[arg(long)]
        json: bool,
        #[arg(long, help = "Only show peers currently online")]
        online: bool,
        #[arg(
            long,
            help = "Register discovered peers for tokenless Tailscale-authenticated mux access"
        )]
        add: bool,
    },
}

fn hosts_file(paths: &Paths) -> std::path::PathBuf {
    paths.config.join("hosts.json")
}

fn valid_name(name: &str) -> bool {
    valid_node_name(name)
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

pub(crate) fn has_registered_hosts(paths: &Paths) -> bool {
    load(paths).is_ok_and(|hosts| !hosts.is_empty())
}

pub fn nodes_config_file(paths: &Paths) -> std::path::PathBuf {
    paths.config.join(NODES_FILE_NAME)
}

fn load_nodes_config(paths: &Paths) -> Result<(NodesFile, bool)> {
    let path = nodes_config_file(paths);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((NodesFile::default(), false));
        }
        Err(error) => bail!("could not read {}: {error}", path.display()),
    };
    let file = parse_nodes_file(&text).map_err(|error| eyre!("{}: {error}", path.display()))?;
    Ok((file, true))
}

pub fn write_nodes_config_template(paths: &Paths, force: bool) -> Result<std::path::PathBuf> {
    let path = nodes_config_file(paths);
    if path.exists() && !force {
        bail!(
            "{} already exists; use `hyperlattice nodes init --force` to replace it",
            path.display()
        );
    }
    std::fs::create_dir_all(&paths.config)?;
    let tmp = paths.config.join("nodes.toml.tmp");
    std::fs::write(&tmp, NODES_FILE_TEMPLATE)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

#[derive(Debug, Subcommand)]
pub enum NodesCommand {
    #[command(about = "Write an annotated nodes.toml template")]
    Init {
        #[arg(long, help = "Replace an existing nodes.toml")]
        force: bool,
    },
    #[command(about = "Validate nodes.toml without contacting any node")]
    Validate {
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
}

pub fn run_nodes_command(paths: &Paths, command: NodesCommand) -> Result<()> {
    match command {
        NodesCommand::Init { force } => {
            let path = write_nodes_config_template(paths, force)?;
            println!("wrote {}", path.display());
        }
        NodesCommand::Validate { json } => {
            let loaded = load_nodes_config(paths);
            if let Err(error) = loaded {
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "path": nodes_config_file(paths),
                            "configured": nodes_config_file(paths).exists(),
                            "valid": false,
                            "error": error.to_string(),
                        }))?
                    );
                }
                return Err(error);
            }
            let (file, exists) = loaded.unwrap();
            let auth = file
                .nodes
                .iter()
                .map(|node| {
                    effective_auth(node)
                        .map(|auth| auth.as_str())
                        .unwrap_or("invalid")
                })
                .collect::<Vec<_>>();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "path": nodes_config_file(paths),
                        "configured": exists,
                        "valid": true,
                        "discovery": file.discovery,
                        "nodes": file.nodes.len(),
                        "auth": auth,
                    }))?
                );
            } else {
                println!("nodes.toml valid: {}", nodes_config_file(paths).display());
                println!(
                    "discovery: tailscale {}, online-only {}, port {}, cache {}s",
                    if file.discovery.tailscale {
                        "on"
                    } else {
                        "off"
                    },
                    if file.discovery.online_only {
                        "on"
                    } else {
                        "off"
                    },
                    file.discovery.port,
                    file.discovery.cache_seconds
                );
                println!("static nodes: {}", file.nodes.len());
                for (node, auth) in file.nodes.iter().zip(auth) {
                    println!(
                        "  {}  {}  {}{}",
                        node.name,
                        node.endpoint,
                        auth,
                        if node.enabled { "" } else { "  disabled" }
                    );
                }
                if !exists {
                    println!(
                        "no nodes.toml found; registry hosts and local probing remain enabled"
                    );
                }
            }
        }
    }
    Ok(())
}

pub fn resolve(paths: &Paths, name: &str) -> Result<RemoteHost> {
    let (config, _) = load_nodes_config(paths)?;
    if let Some(node) = config
        .nodes
        .iter()
        .find(|node| node.enabled && node.name.eq_ignore_ascii_case(name))
    {
        let (host, _, pre_error) = configured_remote_host(node)?;
        if let Some(error) = pre_error {
            bail!(error);
        }
        return Ok(host);
    }
    if let Some(host) = load(paths)?.get(name).cloned() {
        return Ok(host);
    }
    if config.discovery.tailscale
        && let Ok(bytes) = std::fs::read(tailscale_discovery_cache_file(paths))
        && let Some(cache) = decode_tailscale_discovery_cache(&bytes)
        && discovery_cache_age_valid(cache.fetched_at, config.discovery.cache_seconds)
        && let Some(peer) = cache
            .peers
            .iter()
            .find(|peer| peer.registry_name.eq_ignore_ascii_case(name))
        && let Some(ip) = peer.preferred_ip
    {
        return Ok(RemoteHost {
            name: peer.registry_name.to_string(),
            endpoint: tcp_endpoint_for_ip(ip, config.discovery.port),
            token: None,
            tailscale: true,
        });
    }
    Err(eyre!("remote host not found: {name}"))
}

#[doc(hidden)]
pub fn connection_args(host: &RemoteHost) -> hl_mux::cli::ConnectionArgs {
    hl_mux::cli::ConnectionArgs {
        server: Some(host.endpoint.clone()),
        token: host
            .token
            .clone()
            .or_else(|| (host.tailscale && host.endpoint.starts_with("tcp://")).then(String::new)),
        host: None,
    }
}

fn validate_host_endpoint(endpoint: &str) -> Result<()> {
    validate_endpoint(endpoint)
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
        .unwrap_or_default();
    MuxClient::connect(&host.endpoint, &token).await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeReport {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub endpoint: String,
    pub online: bool,
    pub node: Option<NodeInfo>,
    pub sessions: Option<usize>,
    pub panes: Option<usize>,
    pub memory_bytes: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
    #[serde(default)]
    pub source: NodeSource,
    #[serde(default)]
    pub auth: NodeAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<DeclaredNodeCapabilities>,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub probed_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl NodeReport {
    pub fn strict_failure(&self) -> bool {
        !self.online && (self.source != NodeSource::Discovered || self.node.is_some())
    }
}

#[derive(Clone, Debug)]
struct NodeTarget {
    index: usize,
    host: Option<RemoteHost>,
    autostart: bool,
    source: NodeSource,
    auth: NodeAuthMethod,
    declared: Option<DeclaredNodeCapabilities>,
    pre_error: Option<String>,
    probe_timeout: Option<Duration>,
}

impl NodeTarget {
    fn name(&self) -> &str {
        self.host
            .as_ref()
            .map_or("local", |host| host.name.as_str())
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
    if let Some(node) = &report.node {
        return format!("{}/{}", node.os, node.arch);
    }
    report.declared.as_ref().map_or_else(
        || "-".into(),
        |declared| {
            format!(
                "{}/{}",
                declared.os.as_deref().unwrap_or("-"),
                declared.arch.as_deref().unwrap_or("-")
            )
        },
    )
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

fn report_tags(report: &NodeReport) -> Vec<&str> {
    let mut tags: Vec<&str> = Vec::new();
    if let Some(node) = &report.node {
        for tag in &node.tags {
            if !tags.iter().any(|known| known.eq_ignore_ascii_case(tag)) {
                tags.push(tag.as_str());
            }
        }
    }
    if let Some(declared) = &report.declared {
        for tag in &declared.tags {
            if !tags.iter().any(|known| known.eq_ignore_ascii_case(tag)) {
                tags.push(tag.as_str());
            }
        }
    }
    tags
}

fn node_tags_text(report: &NodeReport) -> String {
    let tags = report_tags(report);
    if tags.is_empty() {
        "-".into()
    } else {
        tags.join(",")
    }
}

fn print_aligned_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers
        .iter()
        .map(|header| UnicodeWidthStr::width(*header))
        .collect();
    for row in rows {
        for (index, value) in row.iter().enumerate() {
            if index + 1 < headers.len() {
                widths[index] = widths[index].max(UnicodeWidthStr::width(value.as_str()));
            }
        }
    }
    let mut line = String::new();
    let mut print_row = |row: &[String]| {
        line.clear();
        for (index, value) in row.iter().enumerate() {
            line.push_str(value);
            if index + 1 < headers.len() {
                let padding =
                    widths[index].saturating_sub(UnicodeWidthStr::width(value.as_str())) + 2;
                line.extend(std::iter::repeat_n(' ', padding));
            }
        }
        println!("{line}");
    };
    print_row(
        &headers
            .iter()
            .map(|header| (*header).to_owned())
            .collect::<Vec<_>>(),
    );
    for row in rows {
        print_row(row);
    }
}

fn hides_unavailable_discovered_candidate(report: &NodeReport) -> bool {
    report.source == NodeSource::Discovered && !report.online && report.node.is_none()
}

fn print_node_reports(reports: &[NodeReport], json: bool, show_all: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    let hidden = if show_all {
        0
    } else {
        reports
            .iter()
            .filter(|report| hides_unavailable_discovered_candidate(report))
            .count()
    };
    let visible = reports
        .iter()
        .filter(|report| show_all || !hides_unavailable_discovered_candidate(report))
        .collect::<Vec<_>>();
    let online = visible.iter().filter(|report| report.online).count();
    let static_nodes = visible
        .iter()
        .filter(|report| report.source == NodeSource::Static)
        .count();
    let discovered = visible
        .iter()
        .filter(|report| report.source == NodeSource::Discovered)
        .count();
    println!(
        "{} {} ({} online, {} static, {} discovered)",
        visible.len(),
        if visible.len() == 1 { "node" } else { "nodes" },
        online,
        static_nodes,
        discovered
    );
    if hidden > 0 {
        println!(
            "{} unavailable speculative Tailscale {} hidden; use --all to show {}",
            hidden,
            if hidden == 1 {
                "candidate"
            } else {
                "candidates"
            },
            if hidden == 1 { "it" } else { "them" }
        );
    }
    let rows = visible
        .iter()
        .map(|report| {
            vec![
                if report.aliases.is_empty() {
                    report.name.clone()
                } else {
                    format!("{}(+{})", report.name, report.aliases.join(","))
                },
                report.source.as_str().to_owned(),
                if report.cached {
                    "cached".into()
                } else if report.online {
                    "online".into()
                } else {
                    "offline".into()
                },
                report.auth.as_str().to_owned(),
                node_text(report),
                platform_text(report),
                node_tags_text(report),
                report
                    .sessions
                    .map_or_else(|| "-".into(), |n| n.to_string()),
                report.panes.map_or_else(|| "-".into(), |n| n.to_string()),
                memory_text(report.memory_bytes),
                report
                    .rtt_ms
                    .map_or_else(|| "-".into(), |rtt| format!("{rtt:.1}ms")),
                age_text(report.probed_at),
                report.endpoint.clone(),
            ]
        })
        .collect::<Vec<_>>();
    print_aligned_table(
        &[
            "NAME", "SRC", "STATUS", "AUTH", "NODE", "PLATFORM", "TAGS", "SESSIONS", "PANES",
            "MEMORY", "RTT", "AGE", "ENDPOINT",
        ],
        &rows,
    );
    for report in visible {
        if let Some(error) = &report.error {
            println!("  {} error: {error}", report.name);
        }
    }
    Ok(())
}

fn node_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("node-cache.json")
}

fn write_node_cache(paths: &Paths, reports: &[NodeReport]) -> Result<()> {
    std::fs::create_dir_all(&paths.data)?;
    let bytes = serde_json::to_vec(reports)?;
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

fn cached_nodes(paths: &Paths, json: bool, show_all: bool) -> Result<Vec<NodeReport>> {
    let bytes = std::fs::read(node_cache_file(paths))
        .map_err(|_| eyre!("no cached node reports; run `hyperlattice nodes` first"))?;
    let mut reports: Vec<NodeReport> = serde_json::from_slice(&bytes)?;
    for report in &mut reports {
        report.cached = true;
    }
    print_node_reports(&reports, json, show_all)?;
    Ok(reports)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscalePeer {
    pub name: String,
    pub registry_name: String,
    pub dns_name: Option<String>,
    pub os: Option<String>,
    pub online: bool,
    pub ips: Vec<String>,
    pub tags: Vec<String>,
}

fn registry_name_bytes(raw: &str) -> ([u8; 64], usize) {
    let mut output = [0_u8; 64];
    let mut len = 0_usize;
    let mut last_dash = false;
    for byte in raw.bytes().map(|byte| byte.to_ascii_lowercase()) {
        let valid = byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
        let byte = if valid { byte } else { b'-' };
        if byte == b'-' {
            if len == 0 || last_dash {
                continue;
            }
            last_dash = true;
        } else {
            last_dash = false;
        }
        if len < output.len() {
            output[len] = byte;
            len += 1;
        }
    }
    while len > 0 && output[len - 1] == b'-' {
        len -= 1;
    }
    if len == 0 {
        const FALLBACK: &[u8] = b"tailscale-peer";
        output[..FALLBACK.len()].copy_from_slice(FALLBACK);
        len = FALLBACK.len();
    }
    (output, len)
}

fn registry_name(raw: &str) -> String {
    let (output, len) = registry_name_bytes(raw);
    std::str::from_utf8(&output[..len])
        .expect("registry names are ASCII")
        .to_owned()
}

fn compact_registry_name(raw: &str) -> CompactString {
    let (output, len) = registry_name_bytes(raw);
    CompactString::new(std::str::from_utf8(&output[..len]).expect("registry names are ASCII"))
}

struct TailscaleStatus<T> {
    peers: Vec<T>,
}

impl<'de, T> Deserialize<'de> for TailscaleStatus<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StatusVisitor<T>(std::marker::PhantomData<fn() -> T>);

        impl<'de, T> serde::de::Visitor<'de> for StatusVisitor<T>
        where
            T: Deserialize<'de>,
        {
            type Value = TailscaleStatus<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a tailscale status object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut peers = Vec::new();
                while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
                    if key.as_ref() == "Peer" {
                        peers = map.next_value::<TailscalePeerEntries<T>>()?.peers;
                    } else {
                        let _ = map.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(TailscaleStatus { peers })
            }
        }

        deserializer.deserialize_map(StatusVisitor(std::marker::PhantomData))
    }
}

struct TailscalePeerEntries<T> {
    peers: Vec<T>,
}

impl<'de, T> Deserialize<'de> for TailscalePeerEntries<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct PeerEntriesVisitor<T>(std::marker::PhantomData<fn() -> T>);

        impl<'de, T> serde::de::Visitor<'de> for PeerEntriesVisitor<T>
        where
            T: Deserialize<'de>,
        {
            type Value = TailscalePeerEntries<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a tailscale peer map")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut peers = Vec::new();
                while map.next_key::<serde::de::IgnoredAny>()?.is_some() {
                    peers.push(map.next_value::<T>()?);
                }
                Ok(TailscalePeerEntries { peers })
            }
        }

        deserializer.deserialize_map(PeerEntriesVisitor(std::marker::PhantomData))
    }
}

pub fn parse_tailscale_status(bytes: &[u8]) -> Result<Vec<TailscalePeer>> {
    use std::borrow::Cow;

    #[derive(Deserialize)]
    struct Peer<'a> {
        #[serde(rename = "HostName", default, borrow)]
        host_name: Option<Cow<'a, str>>,
        #[serde(rename = "DNSName", default, borrow)]
        dns_name: Option<Cow<'a, str>>,
        #[serde(rename = "OS", default, borrow)]
        os: Option<Cow<'a, str>>,
        #[serde(rename = "Online", default)]
        online: bool,
        #[serde(rename = "TailscaleIPs", default, borrow)]
        ips: Vec<Cow<'a, str>>,
        #[serde(rename = "Tags", default, borrow)]
        tags: Vec<Cow<'a, str>>,
    }

    let status: TailscaleStatus<Peer<'_>> = sonic_rs::from_slice(bytes)?;
    let mut peers = Vec::with_capacity(status.peers.len());
    for peer in status.peers {
        let dns_name = peer
            .dns_name
            .as_deref()
            .map(|name| name.trim_end_matches('.'))
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        let host_name = peer.host_name.as_deref().filter(|name| !name.is_empty());
        let dns_fallback = dns_name
            .as_deref()
            .and_then(|name| name.split('.').next())
            .filter(|name| !name.is_empty());
        let name = host_name
            .or(dns_fallback)
            .unwrap_or("tailscale-peer")
            .to_owned();
        let ips: Vec<String> = peer.ips.iter().map(|ip| ip.as_ref().to_owned()).collect();
        peers.push(TailscalePeer {
            registry_name: registry_name(&name),
            name,
            dns_name,
            os: peer.os.as_deref().map(str::to_owned),
            online: peer.online,
            ips,
            tags: peer
                .tags
                .iter()
                .map(|tag| tag.as_ref().to_owned())
                .collect(),
        });
    }
    peers.sort_unstable_by(|left, right| left.registry_name.cmp(&right.registry_name));
    Ok(peers)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailscaleDiscoveryPeer {
    pub registry_name: CompactString,
    pub os: Option<CompactString>,
    pub online: bool,
    pub preferred_ip: Option<CompactString>,
}

struct CompactText(CompactString);

impl<'de> Deserialize<'de> for CompactText {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct CompactTextVisitor;

        impl<'de> serde::de::Visitor<'de> for CompactTextVisitor {
            type Value = CompactText;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string")
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(CompactText(CompactString::new(value)))
            }

            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                value: &'de str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(CompactText(CompactString::new(value)))
            }

            fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
                Ok(CompactText(CompactString::new(value)))
            }
        }

        deserializer.deserialize_str(CompactTextVisitor)
    }
}

struct DnsName(CompactString);

impl<'de> Deserialize<'de> for DnsName {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        fn dns_name(value: &str) -> DnsName {
            let name = value
                .trim_end_matches('.')
                .split('.')
                .next()
                .unwrap_or_default();
            DnsName(CompactString::new(name))
        }

        struct DnsNameVisitor;

        impl<'de> serde::de::Visitor<'de> for DnsNameVisitor {
            type Value = DnsName;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a tailscale DNS name")
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                Ok(dns_name(value))
            }

            fn visit_borrowed_str<E>(self, value: &'de str) -> std::result::Result<Self::Value, E> {
                Ok(dns_name(value))
            }

            fn visit_string<E>(self, value: String) -> std::result::Result<Self::Value, E> {
                Ok(dns_name(&value))
            }
        }

        deserializer.deserialize_str(DnsNameVisitor)
    }
}

impl<'de> Deserialize<'de> for TailscaleDiscoveryPeer {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        enum Field {
            HostName,
            DnsName,
            Os,
            Online,
            Ips,
            Ignored,
        }

        impl<'de> Deserialize<'de> for Field {
            fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct FieldVisitor;

                impl serde::de::Visitor<'_> for FieldVisitor {
                    type Value = Field;

                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("a tailscale peer field")
                    }

                    fn visit_str<E>(self, value: &str) -> std::result::Result<Self::Value, E> {
                        Ok(match value {
                            "HostName" => Field::HostName,
                            "DNSName" => Field::DnsName,
                            "OS" => Field::Os,
                            "Online" => Field::Online,
                            "TailscaleIPs" => Field::Ips,
                            _ => Field::Ignored,
                        })
                    }
                }

                deserializer.deserialize_identifier(FieldVisitor)
            }
        }

        struct PreferredIp(Option<CompactString>);

        impl<'de> Deserialize<'de> for PreferredIp {
            fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
            where
                D: serde::Deserializer<'de>,
            {
                struct PreferredIpVisitor;

                impl<'de> serde::de::Visitor<'de> for PreferredIpVisitor {
                    type Value = PreferredIp;

                    fn expecting(
                        &self,
                        formatter: &mut std::fmt::Formatter<'_>,
                    ) -> std::fmt::Result {
                        formatter.write_str("a list of tailscale IP addresses")
                    }

                    fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
                    where
                        A: serde::de::SeqAccess<'de>,
                    {
                        let mut first = None;
                        let mut first_is_ipv4 = false;
                        let mut later_ipv4 = None;
                        while let Some(ip) = seq.next_element::<CompactText>()? {
                            let ip = ip.0;
                            let ipv4 = ip.parse::<std::net::Ipv4Addr>().is_ok();
                            if first.is_none() {
                                first_is_ipv4 = ipv4;
                                first = Some(ip);
                            } else if ipv4 && !first_is_ipv4 && later_ipv4.is_none() {
                                later_ipv4 = Some(ip);
                            }
                        }
                        let preferred = if first_is_ipv4 {
                            first
                        } else {
                            later_ipv4.or(first)
                        };
                        Ok(PreferredIp(preferred))
                    }
                }

                deserializer.deserialize_seq(PreferredIpVisitor)
            }
        }

        struct PeerVisitor;

        impl<'de> serde::de::Visitor<'de> for PeerVisitor {
            type Value = TailscaleDiscoveryPeer;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a tailscale peer object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut host_name = None;
                let mut dns_name = None;
                let mut os = None;
                let mut online = false;
                let mut preferred_ip = None;
                while let Some(field) = map.next_key::<Field>()? {
                    match field {
                        Field::HostName => {
                            host_name = map.next_value::<Option<CompactText>>()?.map(|text| text.0);
                        }
                        Field::DnsName => {
                            dns_name = map.next_value::<Option<DnsName>>()?.map(|text| text.0);
                        }
                        Field::Os => {
                            os = map.next_value::<Option<CompactText>>()?.map(|text| text.0);
                        }
                        Field::Online => online = map.next_value()?,
                        Field::Ips => {
                            preferred_ip = map.next_value::<PreferredIp>()?.0;
                        }
                        Field::Ignored => {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                let dns_name = dns_name.as_deref().filter(|name| !name.is_empty());
                let host_name = host_name.as_deref().filter(|name| !name.is_empty());
                let name = host_name.or(dns_name).unwrap_or("tailscale-peer");
                Ok(TailscaleDiscoveryPeer {
                    registry_name: compact_registry_name(name),
                    os,
                    online,
                    preferred_ip,
                })
            }
        }

        deserializer.deserialize_map(PeerVisitor)
    }
}

pub fn parse_tailscale_discovery(bytes: &[u8]) -> Result<Vec<TailscaleDiscoveryPeer>> {
    let status: TailscaleStatus<TailscaleDiscoveryPeer> = sonic_rs::from_slice(bytes)?;
    let mut peers = status.peers;
    peers.sort_unstable_by(|left, right| left.registry_name.cmp(&right.registry_name));
    Ok(peers)
}

pub(crate) fn tailscale_binary() -> std::path::PathBuf {
    for candidate in [
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ] {
        let path = std::path::PathBuf::from(candidate);
        if path.exists() {
            return path;
        }
    }
    "tailscale".into()
}

const TAILSCALE_DISCOVERY_CACHE_MAGIC: &[u8; 8] = b"HLTS001\0";
const NO_SHORT_STRING: u8 = u8::MAX;
const NO_ERROR: u32 = u32::MAX;

fn tailscale_discovery_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("tailscale-discovery-cache.bin")
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_be_bytes());
}

fn push_short_string(bytes: &mut Vec<u8>, value: Option<&str>) {
    let Some(value) = value.filter(|value| value.len() < usize::from(NO_SHORT_STRING)) else {
        bytes.push(NO_SHORT_STRING);
        return;
    };
    bytes.push(value.len() as u8);
    bytes.extend_from_slice(value.as_bytes());
}

#[doc(hidden)]
pub fn encode_tailscale_discovery_cache(
    fetched_at: chrono::DateTime<chrono::Utc>,
    peers: &[TailscaleDiscoveryPeer],
    error: Option<&str>,
) -> Vec<u8> {
    let error = error.map(|error| {
        let mut end = error.len().min(4096);
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        &error[..end]
    });
    let mut bytes = Vec::with_capacity(32 + peers.len() * 40 + error.map_or(0, str::len));
    bytes.extend_from_slice(TAILSCALE_DISCOVERY_CACHE_MAGIC);
    bytes.extend_from_slice(&fetched_at.timestamp_millis().to_be_bytes());
    if let Some(error) = error {
        push_u32(&mut bytes, error.len() as u32);
        bytes.extend_from_slice(error.as_bytes());
    } else {
        push_u32(&mut bytes, NO_ERROR);
    }
    push_u32(&mut bytes, peers.len() as u32);
    for peer in peers {
        bytes.push(u8::from(peer.online));
        push_short_string(&mut bytes, Some(&peer.registry_name));
        push_short_string(&mut bytes, peer.os.as_deref());
        push_short_string(&mut bytes, peer.preferred_ip.as_deref());
    }
    bytes
}

fn take<'a>(bytes: &'a [u8], position: &mut usize, len: usize) -> Option<&'a [u8]> {
    let end = position.checked_add(len)?;
    let slice = bytes.get(*position..end)?;
    *position = end;
    Some(slice)
}

fn take_u32(bytes: &[u8], position: &mut usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        take(bytes, position, 4)?.try_into().ok()?,
    ))
}

fn take_short_string<'a>(bytes: &'a [u8], position: &mut usize) -> Option<Option<&'a str>> {
    let len = *take(bytes, position, 1)?.first()?;
    if len == NO_SHORT_STRING {
        return Some(None);
    }
    std::str::from_utf8(take(bytes, position, usize::from(len))?)
        .ok()
        .map(Some)
}

#[doc(hidden)]
pub struct CachedTailscaleDiscovery<'a> {
    pub fetched_at: chrono::DateTime<chrono::Utc>,
    pub error: Option<&'a str>,
    pub peers: Vec<CachedTailscalePeer<'a>>,
}

#[doc(hidden)]
pub struct CachedTailscalePeer<'a> {
    pub registry_name: &'a str,
    pub os: Option<&'a str>,
    pub online: bool,
    pub preferred_ip: Option<&'a str>,
}

impl CachedTailscalePeer<'_> {
    #[doc(hidden)]
    pub fn to_owned_peer(&self) -> TailscaleDiscoveryPeer {
        TailscaleDiscoveryPeer {
            registry_name: CompactString::new(self.registry_name),
            os: self.os.map(CompactString::new),
            online: self.online,
            preferred_ip: self.preferred_ip.map(CompactString::new),
        }
    }
}

fn decode_tailscale_discovery_header(
    bytes: &[u8],
) -> Option<(chrono::DateTime<chrono::Utc>, Option<&str>, usize, usize)> {
    let mut position = 0;
    if take(bytes, &mut position, 8)? != TAILSCALE_DISCOVERY_CACHE_MAGIC {
        return None;
    }
    let millis = i64::from_be_bytes(take(bytes, &mut position, 8)?.try_into().ok()?);
    let fetched_at = chrono::DateTime::from_timestamp_millis(millis)?;
    let error_len = take_u32(bytes, &mut position)?;
    let error = if error_len == NO_ERROR {
        None
    } else {
        Some(std::str::from_utf8(take(bytes, &mut position, error_len as usize)?).ok()?)
    };
    let peer_count = take_u32(bytes, &mut position)? as usize;
    if peer_count > bytes.len().saturating_sub(position) / 4 {
        return None;
    }
    Some((fetched_at, error, position, peer_count))
}

fn take_cached_tailscale_peer<'a>(
    bytes: &'a [u8],
    position: &mut usize,
) -> Option<CachedTailscalePeer<'a>> {
    let online = match *take(bytes, position, 1)?.first()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let registry_name = take_short_string(bytes, position)??;
    if !valid_node_name(registry_name) {
        return None;
    }
    let os = take_short_string(bytes, position)?;
    if os.is_some_and(|os| os.chars().any(char::is_control)) {
        return None;
    }
    let preferred_ip = take_short_string(bytes, position)?;
    if preferred_ip.is_some_and(|ip| ip.parse::<std::net::IpAddr>().is_err()) {
        return None;
    }
    Some(CachedTailscalePeer {
        registry_name,
        os,
        online,
        preferred_ip,
    })
}

#[doc(hidden)]
pub fn decode_tailscale_discovery_cache(bytes: &[u8]) -> Option<CachedTailscaleDiscovery<'_>> {
    let (fetched_at, error, mut position, peer_count) = decode_tailscale_discovery_header(bytes)?;
    let mut peers = Vec::with_capacity(peer_count);
    for _ in 0..peer_count {
        peers.push(take_cached_tailscale_peer(bytes, &mut position)?);
    }
    (position == bytes.len()).then_some(CachedTailscaleDiscovery {
        fetched_at,
        error,
        peers,
    })
}

#[doc(hidden)]
pub struct OwnedTailscaleDiscovery<'a> {
    pub fetched_at: chrono::DateTime<chrono::Utc>,
    pub error: Option<&'a str>,
    pub peers: Vec<TailscaleDiscoveryPeer>,
}

#[doc(hidden)]
pub fn decode_tailscale_discovery_cache_owned(bytes: &[u8]) -> Option<OwnedTailscaleDiscovery<'_>> {
    let (fetched_at, error, mut position, peer_count) = decode_tailscale_discovery_header(bytes)?;
    let mut peers = Vec::with_capacity(peer_count);
    for _ in 0..peer_count {
        peers.push(take_cached_tailscale_peer(bytes, &mut position)?.to_owned_peer());
    }
    (position == bytes.len()).then_some(OwnedTailscaleDiscovery {
        fetched_at,
        error,
        peers,
    })
}

fn write_tailscale_discovery_cache_bytes(paths: &Paths, bytes: &[u8]) -> Result<()> {
    std::fs::create_dir_all(&paths.data)?;
    let tmp = paths.data.join("tailscale-discovery-cache.bin.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, tailscale_discovery_cache_file(paths))?;
    Ok(())
}

fn discovery_cache_age_valid(
    fetched_at: chrono::DateTime<chrono::Utc>,
    cache_seconds: u32,
) -> bool {
    if cache_seconds == 0 {
        return false;
    }
    let age_millis = (chrono::Utc::now() - fetched_at).num_milliseconds();
    (-5_000..=i64::from(cache_seconds) * 1_000).contains(&age_millis)
}

#[derive(Clone)]
struct MemoizedTailscaleDiscovery {
    len: u64,
    modified: Option<std::time::SystemTime>,
    fetched_at: chrono::DateTime<chrono::Utc>,
    peers: Arc<Vec<TailscaleDiscoveryPeer>>,
    error: Option<Arc<str>>,
}

fn memoized_tailscale_discovery() -> &'static std::sync::Mutex<
    std::collections::HashMap<std::path::PathBuf, MemoizedTailscaleDiscovery>,
> {
    static MEMO: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, MemoizedTailscaleDiscovery>>,
    > = std::sync::OnceLock::new();
    MEMO.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn diagnostic_text(raw: &str) -> String {
    let mut output = String::with_capacity(raw.len().min(512));
    let mut pending_space = false;
    for character in raw.chars() {
        if character.is_whitespace() || character.is_control() {
            pending_space = !output.is_empty();
            continue;
        }
        if output.len() + character.len_utf8() + usize::from(pending_space) > 512 {
            break;
        }
        if pending_space {
            output.push(' ');
            pending_space = false;
        }
        output.push(character);
    }
    if output.is_empty() {
        "unknown error".into()
    } else {
        output
    }
}

type SharedTailscaleDiscovery = (Arc<Vec<TailscaleDiscoveryPeer>>, Option<Arc<str>>);

fn read_tailscale_discovery_cache(
    path: &Path,
    cache_seconds: u32,
) -> Option<SharedTailscaleDiscovery> {
    if cache_seconds == 0 {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    let len = metadata.len();
    let modified = metadata.modified().ok();
    if let Some(memo) = memoized_tailscale_discovery()
        .lock()
        .unwrap()
        .get(path)
        .filter(|memo| {
            memo.len == len
                && memo.modified == modified
                && discovery_cache_age_valid(memo.fetched_at, cache_seconds)
        })
        .cloned()
    {
        return Some((memo.peers, memo.error));
    }

    let bytes = std::fs::read(path).ok()?;
    let cache = decode_tailscale_discovery_cache_owned(&bytes)?;
    if !discovery_cache_age_valid(cache.fetched_at, cache_seconds) {
        return None;
    }
    let peers = if cache.error.is_none() {
        cache.peers
    } else {
        Vec::new()
    };
    let memo = MemoizedTailscaleDiscovery {
        len,
        modified,
        fetched_at: cache.fetched_at,
        peers: Arc::new(peers),
        error: cache.error.map(|error| Arc::from(diagnostic_text(error))),
    };
    let result = (Arc::clone(&memo.peers), memo.error.clone());
    let mut memos = memoized_tailscale_discovery().lock().unwrap();
    if memos.len() >= 64 {
        memos.clear();
    }
    memos.insert(path.to_path_buf(), memo);
    Some(result)
}

#[doc(hidden)]
pub async fn tailscale_status_peers(
    paths: &Paths,
    discovery: &DiscoveryConfig,
) -> SharedTailscaleDiscovery {
    let cache_path = tailscale_discovery_cache_file(paths);
    if let Some(cached) = read_tailscale_discovery_cache(&cache_path, discovery.cache_seconds) {
        return cached;
    }

    static TAILSCALE_STATUS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = TAILSCALE_STATUS_LOCK.lock().await;
    if let Some(cached) = read_tailscale_discovery_cache(&cache_path, discovery.cache_seconds) {
        return cached;
    }

    let binary = tailscale_binary();
    let mut command = tokio::process::Command::new(&binary);
    command
        .args(["status", "--json"])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let result = match tokio::time::timeout(Duration::from_millis(1200), command.output()).await {
        Ok(Ok(output)) if output.status.success() => {
            match parse_tailscale_discovery(&output.stdout) {
                Ok(peers) => (peers, None),
                Err(error) => (
                    Vec::new(),
                    Some(diagnostic_text(&format!(
                        "could not parse tailscale status: {error}"
                    ))),
                ),
            }
        }
        Ok(Ok(output)) => (
            Vec::new(),
            Some(diagnostic_text(&format!(
                "tailscale status failed: {}",
                String::from_utf8_lossy(&output.stderr)
            ))),
        ),
        Ok(Err(error)) => (
            Vec::new(),
            Some(diagnostic_text(&format!(
                "could not run `{} status --json`: {error}",
                binary.display()
            ))),
        ),
        Err(_) => (
            Vec::new(),
            Some("tailscale status timed out after 1.2s".into()),
        ),
    };
    let cache =
        encode_tailscale_discovery_cache(chrono::Utc::now(), &result.0, result.1.as_deref());
    let _ = write_tailscale_discovery_cache_bytes(paths, &cache);
    (Arc::new(result.0), result.1.map(Arc::from))
}

fn tailscale_endpoint_for_port(peer: &TailscalePeer, port: u16) -> Option<String> {
    peer.ips
        .iter()
        .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
        .or(peer.ips.first())
        .map(|ip| tcp_endpoint_for_ip(ip, port))
}

fn add_tailscale_peers(paths: &Paths, peers: &[TailscalePeer]) -> Result<(usize, usize, usize)> {
    let mut hosts = load(paths)?;
    let mut added = 0_usize;
    let mut already_registered = 0_usize;
    let mut skipped = 0_usize;
    for peer in peers {
        let Some(endpoint) = tailscale_endpoint_for_port(peer, DEFAULT_TAILSCALE_PORT) else {
            skipped += 1;
            continue;
        };
        if hosts.contains_key(&peer.registry_name) {
            already_registered += 1;
            continue;
        }
        hosts.insert(
            peer.registry_name.clone(),
            RemoteHost {
                name: peer.registry_name.clone(),
                endpoint,
                token: None,
                tailscale: true,
            },
        );
        added += 1;
    }
    if added > 0 {
        save(paths, &hosts)?;
    }
    Ok((added, already_registered, skipped))
}

fn discover_tailscale(paths: &Paths, json: bool, online_only: bool, add: bool) -> Result<()> {
    let binary = tailscale_binary();
    let output = std::process::Command::new(&binary)
        .args(["status", "--json"])
        .output()
        .map_err(|error| {
            eyre!(
                "could not run `{} status --json`: {error}. Install Tailscale or put tailscale in PATH",
                binary.display()
            )
        })?;
    if !output.status.success() {
        bail!(
            "tailscale status failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut peers = parse_tailscale_status(&output.stdout)?;
    if online_only {
        peers.retain(|peer| peer.online);
    }
    let (added, already_registered, skipped) = if add {
        add_tailscale_peers(paths, &peers)?
    } else {
        (0, 0, 0)
    };
    if json {
        let output: Vec<_> = peers
            .iter()
            .map(|peer| {
                let mut value = serde_json::to_value(peer).unwrap_or_default();
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "suggested_endpoint".into(),
                        tailscale_endpoint_for_port(peer, DEFAULT_TAILSCALE_PORT)
                            .map_or(serde_json::Value::Null, serde_json::Value::String),
                    );
                }
                value
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&output)?);
        if add {
            eprintln!(
                "registered {added} Tailscale peer(s); {already_registered} already registered, {skipped} skipped"
            );
        }
        return Ok(());
    }
    println!("NAME	STATUS	OS	TAILSCALE IPS	SUGGESTED ENDPOINT");
    for peer in &peers {
        println!(
            "{}	{}	{}	{}	{}",
            peer.registry_name,
            if peer.online { "online" } else { "offline" },
            peer.os.as_deref().unwrap_or("-"),
            if peer.ips.is_empty() {
                "-".into()
            } else {
                peer.ips.join(",")
            },
            tailscale_endpoint_for_port(peer, DEFAULT_TAILSCALE_PORT)
                .as_deref()
                .unwrap_or("-"),
        );
    }
    if add {
        println!(
            "registered {added} Tailscale peer(s); {already_registered} already registered, {skipped} skipped"
        );
    } else if !peers.is_empty() {
        println!(
            "Register peers with `hyperlattice hosts discover --add` for Tailscale-authenticated access, or `hyperlattice hosts add NAME ENDPOINT --token TOKEN`."
        );
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoNodeSelection {
    pub host: Option<String>,
    pub node: String,
    pub fresh: bool,
    pub constraint_missing: bool,
}

const AUTO_NODE_CACHE_MAX_AGE_SECONDS: i64 = 300;

fn report_has_tag(report: &NodeReport, wanted: &str) -> bool {
    report
        .node
        .as_ref()
        .is_some_and(|node| node.tags.iter().any(|tag| tag.eq_ignore_ascii_case(wanted)))
        || report.declared.as_ref().is_some_and(|declared| {
            declared
                .tags
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(wanted))
        })
}

fn report_os(report: &NodeReport) -> Option<&str> {
    report.node.as_ref().map(|node| node.os.as_str()).or(report
        .declared
        .as_ref()
        .and_then(|declared| declared.os.as_deref()))
}

fn report_arch(report: &NodeReport) -> Option<&str> {
    report
        .node
        .as_ref()
        .map(|node| node.arch.as_str())
        .or(report
            .declared
            .as_ref()
            .and_then(|declared| declared.arch.as_deref()))
}

fn report_matches_auto_constraints(report: &NodeReport, requirements: &str) -> bool {
    requirements
        .split(',')
        .map(str::trim)
        .filter(|requirement| !requirement.is_empty())
        .all(|requirement| {
            let (kind, value) = requirement
                .split_once('=')
                .or_else(|| requirement.split_once(':'))
                .unwrap_or(("tag", requirement));
            match kind {
                "tag" => report_has_tag(report, value),
                "os" => report_os(report).is_some_and(|os| os.eq_ignore_ascii_case(value)),
                "arch" => report_arch(report).is_some_and(|arch| arch.eq_ignore_ascii_case(value)),
                "repo" | "repository" => report.declared.as_ref().is_some_and(|declared| {
                    declared
                        .repositories
                        .iter()
                        .any(|repository| repository.eq_ignore_ascii_case(value))
                }),
                "provider" => report.declared.as_ref().is_some_and(|declared| {
                    declared
                        .providers
                        .iter()
                        .any(|provider| provider.eq_ignore_ascii_case(value))
                }),
                _ => false,
            }
        })
}

fn local_auto_node(fresh: bool) -> AutoNodeSelection {
    AutoNodeSelection {
        host: None,
        node: "local".into(),
        fresh,
        constraint_missing: false,
    }
}

pub fn select_auto_node(paths: &Paths, required_tag: Option<&str>) -> AutoNodeSelection {
    let Ok(bytes) = std::fs::read(node_cache_file(paths)) else {
        return local_auto_node(false);
    };
    let Ok(reports) = serde_json::from_slice::<Vec<NodeReport>>(&bytes) else {
        return local_auto_node(false);
    };
    let now = chrono::Utc::now();
    let mut seen_nodes = std::collections::HashSet::new();
    let best = reports
        .iter()
        .filter(|report| report.online)
        .filter(|report| {
            required_tag.is_none_or(|required| report_matches_auto_constraints(report, required))
        })
        .filter(|report| {
            report
                .declared
                .as_ref()
                .and_then(|declared| declared.max_concurrency)
                .is_none_or(|max| report.sessions.is_some_and(|sessions| sessions < max))
        })
        .filter(|report| {
            report.probed_at.is_some_and(|probed_at| {
                (now - probed_at).num_seconds() <= AUTO_NODE_CACHE_MAX_AGE_SECONDS
            })
        })
        .filter(|report| {
            report
                .node
                .as_ref()
                .is_none_or(|node| seen_nodes.insert(node.id.clone()))
        })
        .min_by_key(|report| {
            (
                report.panes.unwrap_or(usize::MAX),
                usize::from(report.name != "local"),
                report.memory_bytes.unwrap_or(u64::MAX),
                report.rtt_ms.map_or(u64::MAX, |rtt| (rtt * 1_000.0) as u64),
            )
        });
    best.map_or_else(
        || {
            let mut selection = local_auto_node(false);
            selection.constraint_missing = required_tag.is_some();
            selection
        },
        |report| AutoNodeSelection {
            host: (report.name != "local").then(|| report.name.clone()),
            node: report
                .node
                .as_ref()
                .map(|node| node.name.clone())
                .unwrap_or_else(|| report.name.clone()),
            fresh: true,
            constraint_missing: false,
        },
    )
}

struct NodeTargetPlan {
    targets: Vec<NodeTarget>,
    warnings: Vec<String>,
}

fn registry_auth(host: &RemoteHost) -> NodeAuthMethod {
    if host.endpoint.starts_with("ssh://") {
        NodeAuthMethod::Ssh
    } else if host.tailscale {
        NodeAuthMethod::Tailscale
    } else if host.token.is_some() {
        NodeAuthMethod::Token
    } else {
        NodeAuthMethod::Unknown
    }
}

fn configured_remote_host(
    node: &ConfiguredNode,
) -> Result<(RemoteHost, NodeAuthMethod, Option<String>)> {
    let auth = effective_auth(node)?;
    let (token, pre_error) = if auth == NodeAuthMethod::TokenEnv {
        let variable = node.token_env.as_deref().unwrap_or_default();
        match std::env::var(variable) {
            Ok(token) if !token.is_empty() => (Some(token), None),
            _ => (
                None,
                Some(format!(
                    "environment variable {variable} is not set for token-authenticated node {}",
                    node.name
                )),
            ),
        }
    } else {
        (None, None)
    };
    Ok((
        RemoteHost {
            name: node.name.clone(),
            endpoint: node.endpoint.clone(),
            token,
            tailscale: auth == NodeAuthMethod::Tailscale,
        },
        auth,
        pre_error,
    ))
}

fn configured_node_target(node: &ConfiguredNode, autostart: bool) -> Result<NodeTarget> {
    let (host, auth, pre_error) = configured_remote_host(node)?;
    Ok(NodeTarget {
        index: 0,
        host: Some(host),
        autostart,
        source: NodeSource::Static,
        auth,
        declared: node.capabilities(),
        pre_error,
        probe_timeout: None,
    })
}

fn tcp_endpoint_for_ip(ip: &str, port: u16) -> String {
    if ip.contains(':') {
        format!("tcp://[{ip}]:{port}")
    } else {
        format!("tcp://{ip}:{port}")
    }
}

fn discovered_node_target(
    peer: &TailscaleDiscoveryPeer,
    discovery: &DiscoveryConfig,
    autostart: bool,
) -> Option<NodeTarget> {
    let endpoint = tcp_endpoint_for_ip(peer.preferred_ip.as_deref()?, discovery.port);
    Some(NodeTarget {
        index: 0,
        host: Some(RemoteHost {
            name: peer.registry_name.to_string(),
            endpoint,
            token: None,
            tailscale: true,
        }),
        autostart,
        source: NodeSource::Discovered,
        auth: NodeAuthMethod::Tailscale,
        declared: peer.os.as_ref().map(|os| DeclaredNodeCapabilities {
            os: Some(os.to_string()),
            ..DeclaredNodeCapabilities::default()
        }),
        pre_error: (!peer.online).then(|| "tailscale peer is offline".into()),
        probe_timeout: Some(Duration::from_millis(u64::from(discovery.probe_timeout_ms))),
    })
}

fn endpoint_key(endpoint: &str) -> String {
    endpoint.trim().to_ascii_lowercase()
}

fn push_node_target(
    targets: &mut Vec<NodeTarget>,
    names: &mut std::collections::HashSet<String>,
    endpoints: &mut std::collections::HashSet<String>,
    target: NodeTarget,
) {
    let name_key = target.name().to_ascii_lowercase();
    if !names.insert(name_key) {
        return;
    }
    if let Some(host) = &target.host
        && !endpoints.insert(endpoint_key(&host.endpoint))
    {
        names.remove(&target.name().to_ascii_lowercase());
        return;
    }
    targets.push(target);
}

async fn node_targets(
    paths: &Paths,
    autostart: bool,
    discovery_override: Option<bool>,
) -> Result<NodeTargetPlan> {
    let (config, _) = load_nodes_config(paths)?;
    let mut targets = Vec::new();
    let mut names = std::collections::HashSet::new();
    let mut endpoints = std::collections::HashSet::new();
    push_node_target(
        &mut targets,
        &mut names,
        &mut endpoints,
        NodeTarget {
            index: 0,
            host: None,
            autostart,
            source: NodeSource::Local,
            auth: NodeAuthMethod::Local,
            declared: None,
            pre_error: None,
            probe_timeout: None,
        },
    );

    for node in config.nodes.iter().filter(|node| node.enabled) {
        push_node_target(
            &mut targets,
            &mut names,
            &mut endpoints,
            configured_node_target(node, autostart)?,
        );
    }

    for host in load(paths)?.into_values() {
        let auth = registry_auth(&host);
        push_node_target(
            &mut targets,
            &mut names,
            &mut endpoints,
            NodeTarget {
                index: 0,
                host: Some(host),
                autostart,
                source: NodeSource::Registry,
                auth,
                declared: None,
                pre_error: None,
                probe_timeout: None,
            },
        );
    }

    let mut warnings = Vec::new();
    let discover = discovery_override.unwrap_or(config.discovery.tailscale);
    if discover {
        let (peers, warning) = tailscale_status_peers(paths, &config.discovery).await;
        if let Some(warning) = warning {
            warnings.push(warning.to_string());
        }
        for peer in peers.iter() {
            if config.discovery.online_only && !peer.online {
                continue;
            }
            if let Some(target) = discovered_node_target(peer, &config.discovery, autostart) {
                push_node_target(&mut targets, &mut names, &mut endpoints, target);
            }
        }
    }
    for (index, target) in targets.iter_mut().enumerate() {
        target.index = index;
    }
    Ok(NodeTargetPlan { targets, warnings })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostSessionsReport {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub endpoint: String,
    pub online: bool,
    pub node: Option<NodeInfo>,
    pub memory_bytes: Option<u64>,
    pub sessions: Vec<SessionInfo>,
    #[serde(default)]
    pub session_revision: u64,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
    #[serde(default)]
    pub source: NodeSource,
    #[serde(default)]
    pub auth: NodeAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<DeclaredNodeCapabilities>,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub probed_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn offline_sessions_report(
    target: &NodeTarget,
    endpoint: String,
    error: String,
) -> HostSessionsReport {
    HostSessionsReport {
        name: target.name().to_owned(),
        aliases: Vec::new(),
        endpoint,
        online: false,
        node: None,
        memory_bytes: None,
        sessions: Vec::new(),
        session_revision: 0,
        rtt_ms: None,
        error: Some(error),
        source: target.source,
        auth: target.auth,
        declared: target.declared.clone(),
        cached: false,
        probed_at: Some(chrono::Utc::now()),
    }
}

async fn probe_host_sessions(
    root: std::path::PathBuf,
    target: NodeTarget,
    timeout_duration: Duration,
    prior: Option<HostSessionsReport>,
) -> HostSessionsReport {
    let endpoint_label = target
        .host
        .as_ref()
        .map(|host| host.endpoint.clone())
        .unwrap_or_else(|| "local".into());
    let timeout_duration = target
        .probe_timeout
        .map_or(timeout_duration, |cap| timeout_duration.min(cap));
    let probe = probe_host_sessions_inner(root, target.clone(), prior);
    match tokio::time::timeout(timeout_duration, probe).await {
        Ok(report) => report,
        Err(_) => offline_sessions_report(
            &target,
            endpoint_label,
            format!("timed out after {:.1}s", timeout_duration.as_secs_f64()),
        ),
    }
}

async fn probe_host_sessions_inner(
    root: std::path::PathBuf,
    target: NodeTarget,
    prior: Option<HostSessionsReport>,
) -> HostSessionsReport {
    let endpoint_label = target
        .host
        .as_ref()
        .map(|host| host.endpoint.clone())
        .unwrap_or_else(|| "local".into());
    if let Some(error) = target.pre_error.clone() {
        return offline_sessions_report(&target, endpoint_label, error);
    }
    let client = match target.host.as_ref() {
        Some(host) => match connect_remote_host(host, target.autostart).await {
            Ok(client) => client,
            Err(error) => {
                return offline_sessions_report(&target, endpoint_label, error.to_string());
            }
        },
        None => match MuxClient::connect_root(&root, target.autostart).await {
            Ok(client) => client,
            Err(error) => {
                return offline_sessions_report(&target, endpoint_label, error.to_string());
            }
        },
    };
    let since_revision = prior.as_ref().map_or(0, |report| report.session_revision);
    let session_request =
        if client.supports_capability(hl_mux::wire::CAPABILITY_CONDITIONAL_SESSION_LISTS) {
            Request::ListSessionsConditional { since_revision }
        } else {
            Request::ListSessions
        };
    let started = Instant::now();
    let (status, session_list) = tokio::join!(
        client.request(Request::ServerStatus),
        client.request(session_request)
    );
    let rtt_ms = started.elapsed().as_secs_f64() * 1000.0;
    let status = match status {
        Ok(Response::ServerStatus(status)) => status,
        Err(error) => {
            return offline_sessions_report(&target, endpoint_label, error.to_string());
        }
        _ => {
            return offline_sessions_report(
                &target,
                endpoint_label,
                "unexpected mux response".into(),
            );
        }
    };
    let sessions_revision = match session_list {
        Ok(Response::SessionList(result)) if result.unchanged => prior.and_then(|prior| {
            let same_node = match (&prior.node, &status.node) {
                (Some(prior), Some(current)) => prior.id == current.id,
                (None, None) => true,
                _ => false,
            };
            same_node.then_some((prior.sessions, result.revision))
        }),
        Ok(Response::SessionList(result)) => Some((result.sessions, result.revision)),
        Ok(Response::Sessions(sessions)) => Some((sessions, 0)),
        _ => None,
    };
    let (sessions, session_revision) = match sessions_revision {
        Some(cached) => cached,
        None => match client.request(Request::ListSessions).await {
            Ok(Response::Sessions(sessions)) => (sessions, 0),
            Err(error) => {
                return offline_sessions_report(&target, endpoint_label, error.to_string());
            }
            _ => {
                return offline_sessions_report(
                    &target,
                    endpoint_label,
                    "unexpected mux response".into(),
                );
            }
        },
    };
    let source = target.source;
    let auth = target.auth;
    let declared = target.declared.clone();
    HostSessionsReport {
        name: target.name().to_owned(),
        aliases: Vec::new(),
        endpoint: status.endpoint,
        online: true,
        node: status.node,
        memory_bytes: status.memory_bytes,
        sessions,
        session_revision,
        rtt_ms: Some(rtt_ms),
        error: None,
        source,
        auth,
        declared,
        cached: false,
        probed_at: Some(chrono::Utc::now()),
    }
}

fn print_host_sessions(reports: &[HostSessionsReport], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    println!("HOST\tNODE\tSESSION\tLABEL\tWINDOWS\tPANES\tATTACH");
    for report in reports {
        let mut host = if report.aliases.is_empty() {
            report.name.clone()
        } else {
            format!("{}(+{})", report.name, report.aliases.join(","))
        };
        if report.cached {
            host = format!("{}(cached {})", host, age_text(report.probed_at));
        }
        let node = report.node.as_ref().map_or_else(
            || "-".into(),
            |node| format!("{}#{}", node.name, node.id.short()),
        );
        if report.online && report.sessions.is_empty() {
            println!(
                "{}\t{}\t-\t(no sessions)\t-\t-\t{}",
                host, node, report.endpoint
            );
        }
        for session in &report.sessions {
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                host,
                node,
                session.id.short(),
                session.label.as_deref().unwrap_or("-"),
                session.windows,
                session.panes,
                format_args!(
                    "hyperlattice hosts attach {} {}",
                    report.name,
                    session.id.short()
                ),
            );
        }
        if let Some(error) = &report.error {
            println!(
                "{}\t{}\t-\terror: {}\t-\t-\t{}",
                host, node, error, report.endpoint
            );
        }
    }
    Ok(())
}

fn host_session_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("host-session-cache.json")
}

fn write_host_session_cache(paths: &Paths, reports: &[HostSessionsReport]) -> Result<()> {
    let previous: Vec<HostSessionsReport> = std::fs::read(host_session_cache_file(paths))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut merged = Vec::with_capacity(reports.len());
    for report in reports {
        if report.online {
            merged.push(report.clone());
            continue;
        }
        if let Some(preserved) = previous.iter().find(|candidate| {
            candidate.name == report.name || candidate.aliases.contains(&report.name)
        }) {
            if !merged
                .iter()
                .any(|existing| existing.name == preserved.name)
            {
                let mut preserved = preserved.clone();
                preserved.online = false;
                preserved.error = report.error.clone();
                preserved.source = report.source;
                preserved.auth = report.auth;
                preserved.declared = report.declared.clone();
                preserved.probed_at = report.probed_at;
                merged.push(preserved);
            }
        } else {
            merged.push(report.clone());
        }
    }
    std::fs::create_dir_all(&paths.data)?;
    let bytes = serde_json::to_vec(&merged)?;
    let tmp = paths.data.join("host-session-cache.json.tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, host_session_cache_file(paths))?;
    Ok(())
}

pub(crate) fn read_host_session_cache(paths: &Paths) -> Result<Vec<HostSessionsReport>> {
    let bytes = std::fs::read(host_session_cache_file(paths)).map_err(|_| {
        eyre!("no cached federated sessions; run `hyperlattice hosts sessions` first")
    })?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn cached_host_sessions(paths: &Paths, json: bool) -> Result<Vec<HostSessionsReport>> {
    let mut reports = read_host_session_cache(paths)?;
    for report in &mut reports {
        report.cached = true;
    }
    print_host_sessions(&reports, json)?;
    Ok(reports)
}

async fn probe_host_session_reports_with_warnings(
    paths: &Paths,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
    discovery_override: Option<bool>,
) -> Result<(Vec<HostSessionsReport>, Vec<String>)> {
    let jobs = jobs.clamp(1, 64);
    let plan = node_targets(paths, autostart, discovery_override).await?;
    let mut prior_reports = std::collections::HashMap::new();
    for report in read_host_session_cache(paths).unwrap_or_default() {
        for alias in &report.aliases {
            prior_reports.insert(alias.clone(), report.clone());
        }
        prior_reports.insert(report.name.clone(), report);
    }
    let root = paths.data.join("mux");
    let semaphore = Arc::new(tokio::sync::Semaphore::new(jobs));
    let mut tasks = tokio::task::JoinSet::new();
    let mut reports = Vec::new();
    for target in plan.targets {
        let index = target.index;
        if let Some(error) = target.pre_error.clone() {
            let endpoint = target
                .host
                .as_ref()
                .map(|host| host.endpoint.clone())
                .unwrap_or_else(|| "local".into());
            reports.push((index, offline_sessions_report(&target, endpoint, error)));
            continue;
        }
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| eyre!("node session probe scheduler closed"))?;
        let root = root.clone();
        let prior = prior_reports.remove(target.name());
        tasks.spawn(async move {
            let _permit = permit;
            (
                index,
                probe_host_sessions(root, target, timeout, prior).await,
            )
        });
    }
    while let Some(result) = tasks.join_next().await {
        reports.push(result?);
    }
    reports.sort_by_key(|(index, _)| *index);
    let mut reports: Vec<HostSessionsReport> =
        reports.into_iter().map(|(_, report)| report).collect();
    let mut unique = Vec::<HostSessionsReport>::new();
    for report in reports.drain(..) {
        let duplicate = report.node.as_ref().and_then(|node| {
            unique.iter_mut().find(|existing| {
                existing
                    .node
                    .as_ref()
                    .is_some_and(|existing| existing.id == node.id)
            })
        });
        if let Some(existing) = duplicate {
            existing.aliases.push(report.name);
        } else {
            unique.push(report);
        }
    }
    Ok((unique, plan.warnings))
}

async fn probe_host_session_reports(
    paths: &Paths,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
) -> Result<Vec<HostSessionsReport>> {
    probe_host_session_reports_with_warnings(paths, timeout, jobs, autostart, None)
        .await
        .map(|(reports, _)| reports)
}

async fn host_sessions(
    paths: &Paths,
    json: bool,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
) -> Result<Vec<HostSessionsReport>> {
    let reports = probe_host_session_reports(paths, timeout, jobs, autostart).await?;
    let _ = write_host_session_cache(paths, &reports);
    let nodes = reports
        .iter()
        .map(node_report_from_sessions)
        .collect::<Vec<_>>();
    let _ = write_node_cache(paths, &nodes);
    print_host_sessions(&reports, json)?;
    Ok(reports)
}

fn node_report_from_sessions(report: &HostSessionsReport) -> NodeReport {
    NodeReport {
        name: report.name.clone(),
        aliases: report.aliases.clone(),
        endpoint: report.endpoint.clone(),
        online: report.online,
        node: report.node.clone(),
        sessions: report.online.then_some(report.sessions.len()),
        panes: report.online.then(|| {
            report
                .sessions
                .iter()
                .map(|session| session.panes)
                .sum::<usize>()
        }),
        memory_bytes: report.memory_bytes,
        rtt_ms: report.rtt_ms,
        error: report.error.clone(),
        source: report.source,
        auth: report.auth,
        declared: report.declared.clone(),
        cached: false,
        probed_at: report.probed_at,
    }
}

pub(crate) async fn refresh_topology_caches(paths: &Paths) -> Result<()> {
    static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REFRESH_LOCK.lock().await;
    let reports = probe_host_session_reports(paths, Duration::from_secs(1), 16, false).await?;
    write_host_session_cache(paths, &reports)?;
    let nodes = reports
        .iter()
        .map(node_report_from_sessions)
        .collect::<Vec<_>>();
    write_node_cache(paths, &nodes)
}

#[derive(Clone, Copy, Debug)]
pub struct NodeProbeOptions {
    pub json: bool,
    pub timeout: Duration,
    pub jobs: usize,
    pub autostart: bool,
    pub cached: bool,
    pub discovery_override: Option<bool>,
    pub show_all: bool,
}

pub async fn nodes_probe(
    paths: &Paths,
    options: NodeProbeOptions,
) -> Result<(Vec<NodeReport>, Vec<String>)> {
    if options.cached {
        return cached_nodes(paths, options.json, options.show_all)
            .map(|reports| (reports, Vec::new()));
    }
    let (session_reports, warnings) = probe_host_session_reports_with_warnings(
        paths,
        options.timeout,
        options.jobs,
        options.autostart,
        options.discovery_override,
    )
    .await?;
    let _ = write_host_session_cache(paths, &session_reports);
    let reports = session_reports
        .iter()
        .map(node_report_from_sessions)
        .collect::<Vec<_>>();
    let _ = write_node_cache(paths, &reports);
    print_node_reports(&reports, options.json, options.show_all)?;
    Ok((reports, warnings))
}

pub async fn nodes(
    paths: &Paths,
    json: bool,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
    cached: bool,
) -> Result<Vec<NodeReport>> {
    nodes_probe(
        paths,
        NodeProbeOptions {
            json,
            timeout,
            jobs,
            autostart,
            cached,
            discovery_override: None,
            show_all: false,
        },
    )
    .await
    .map(|(reports, _)| reports)
}

pub async fn run(paths: &Paths, command: HostsCommand) -> Result<()> {
    match command {
        HostsCommand::Add {
            name,
            endpoint,
            token,
            tailscale,
        } => {
            if !valid_name(&name) {
                bail!("host names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            validate_host_endpoint(&endpoint)?;
            if endpoint.starts_with("tcp://")
                && token.as_deref().is_none_or(str::is_empty)
                && !tailscale
            {
                bail!("tcp hosts need --token, HYPERLATTICE_MUX_TOKEN, or --tailscale");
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
                    tailscale,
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
                            "tailscale_auth": host.tailscale,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&public)?);
            } else {
                println!("NAME\tENDPOINT\tAUTH");
                for host in hosts {
                    let auth = if host.endpoint.starts_with("ssh://") {
                        "ssh"
                    } else if host.token.is_some() {
                        "token"
                    } else if host.tailscale {
                        "tailscale"
                    } else {
                        "unconfigured"
                    };
                    println!("{}\t{}\t{}", host.name, host.endpoint, auth);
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
        HostsCommand::Attach { name, session } => {
            let connection = if name == "local" {
                hl_mux::cli::ConnectionArgs::default()
            } else {
                let remote = resolve(paths, &name)?;
                connection_args(&remote)
            };
            hl_mux::cli::run_mux(
                paths.data.join("mux"),
                hl_mux::cli::MuxCommand::Attach { session },
                connection,
            )
            .await?;
        }
        HostsCommand::Sessions {
            json,
            timeout,
            jobs,
            no_autostart,
            cached,
            watch,
        } => {
            if watch {
                if json || cached {
                    bail!("--watch requires live table output");
                }
                let timeout = parse_nodes_timeout(&timeout)?;
                loop {
                    print!("\x1b[2J\x1b[H");
                    host_sessions(paths, false, timeout, jobs, !no_autostart).await?;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            if cached {
                cached_host_sessions(paths, json)?;
            } else {
                let timeout = parse_nodes_timeout(&timeout)?;
                host_sessions(paths, json, timeout, jobs, !no_autostart).await?;
            }
        }
        HostsCommand::Discover { json, online, add } => {
            discover_tailscale(paths, json, online, add)?;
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
                tailscale: false,
            },
        );
        hosts.insert(
            "tailscale-builder".to_owned(),
            RemoteHost {
                name: "tailscale-builder".into(),
                endpoint: "tcp://100.64.0.2:7411".into(),
                token: Some("secret-token".into()),
                tailscale: false,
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
                tailscale: false,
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
                    tailscale: false,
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
                    tailscale: false,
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
                tailscale: false,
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
            HostsCommand::Add {
                name: "tailscale-peer".into(),
                endpoint: "tcp://100.64.0.3:7411".into(),
                token: None,
                tailscale: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(resolve(&paths, "tailscale-peer").unwrap().token, None,);
        assert!(resolve(&paths, "tailscale-peer").unwrap().tailscale);
        let connection = connection_args(&resolve(&paths, "tailscale-peer").unwrap());
        assert_eq!(connection.token.as_deref(), Some(""));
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

    #[test]
    fn tailscale_status_parses_peer_candidates() {
        let sample = br#"{
            "Peer": {
                "nodekey:one": {
                    "HostName": "Workbox 2",
                    "DNSName": "workbox-2.tailnet.ts.net.",
                    "OS": "macos",
                    "Online": true,
                    "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"],
                    "Tags": ["tag:server"]
                },
                "nodekey:two": {
                    "HostName": "builder",
                    "DNSName": "builder.tailnet.ts.net.",
                    "OS": "linux",
                    "Online": false,
                    "TailscaleIPs": ["100.64.0.3"]
                }
            }
        }"#;
        let peers = parse_tailscale_status(sample).unwrap();
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].registry_name, "builder");
        assert!(!peers[0].online);
        assert_eq!(peers[1].registry_name, "workbox-2");
        assert_eq!(peers[1].os.as_deref(), Some("macos"));
        assert_eq!(
            tailscale_endpoint_for_port(&peers[1], DEFAULT_TAILSCALE_PORT).as_deref(),
            Some("tcp://100.64.0.2:7411")
        );
        assert_eq!(peers[1].tags, vec!["tag:server"]);
    }

    #[test]
    fn tailscale_discover_add_registers_tokenless_peers_once() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let peers = vec![
            TailscalePeer {
                name: "Workbox 2".into(),
                registry_name: "workbox-2".into(),
                dns_name: None,
                os: Some("macos".into()),
                online: true,
                ips: vec!["100.64.0.2".into()],
                tags: Vec::new(),
            },
            TailscalePeer {
                name: "endpointless".into(),
                registry_name: "endpointless".into(),
                dns_name: None,
                os: None,
                online: true,
                ips: Vec::new(),
                tags: Vec::new(),
            },
        ];
        assert_eq!(add_tailscale_peers(&paths, &peers).unwrap(), (1, 0, 1));
        assert_eq!(add_tailscale_peers(&paths, &peers).unwrap(), (0, 1, 1));
        let host = resolve(&paths, "workbox-2").unwrap();
        assert_eq!(host.endpoint, "tcp://100.64.0.2:7411");
        assert_eq!(host.token, None);
        assert!(host.tailscale);
        assert!(resolve(&paths, "endpointless").is_err());
    }

    #[tokio::test]
    async fn static_nodes_merge_before_registry_and_dedupe_endpoints() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"
version = 1
[[nodes]]
name = "mesh-builder"
endpoint = "tcp://100.64.0.2:7411"
tags = ["gpu"]
repositories = ["hyperlattice"]
providers = ["codex"]
"#,
        )
        .unwrap();
        let mut hosts = BTreeMap::new();
        hosts.insert(
            "registry-copy".to_owned(),
            RemoteHost {
                name: "registry-copy".into(),
                endpoint: "tcp://100.64.0.2:7411".into(),
                token: Some("secret".into()),
                tailscale: false,
            },
        );
        hosts.insert(
            "ssh-builder".to_owned(),
            RemoteHost {
                name: "ssh-builder".into(),
                endpoint: "ssh://builder@example.com".into(),
                token: None,
                tailscale: false,
            },
        );
        save(&paths, &hosts).unwrap();

        let plan = node_targets(&paths, false, Some(false)).await.unwrap();
        assert_eq!(plan.targets.len(), 3);
        assert_eq!(plan.targets[0].name(), "local");
        assert_eq!(plan.targets[1].name(), "mesh-builder");
        assert_eq!(plan.targets[1].source, NodeSource::Static);
        assert_eq!(plan.targets[1].auth, NodeAuthMethod::Tailscale);
        assert_eq!(
            plan.targets[1].declared.as_ref().unwrap().repositories,
            vec!["hyperlattice"]
        );
        assert_eq!(plan.targets[2].name(), "ssh-builder");
        assert_eq!(plan.targets[2].source, NodeSource::Registry);
        assert_eq!(plan.targets[2].auth, NodeAuthMethod::Ssh);
    }

    #[tokio::test]
    async fn discovery_cache_supplies_online_and_offline_peer_targets() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"
version = 1
[discovery]
tailscale = true
online_only = false
port = 7412
cache_seconds = 60
"#,
        )
        .unwrap();
        let peers = vec![
            TailscaleDiscoveryPeer {
                registry_name: "online-box".into(),
                os: Some("linux".into()),
                online: true,
                preferred_ip: Some("100.64.0.4".into()),
            },
            TailscaleDiscoveryPeer {
                registry_name: "offline-box".into(),
                os: Some("macos".into()),
                online: false,
                preferred_ip: Some("100.64.0.5".into()),
            },
        ];
        let cache = encode_tailscale_discovery_cache(chrono::Utc::now(), &peers, None);
        write_tailscale_discovery_cache_bytes(&paths, &cache).unwrap();

        let plan = node_targets(&paths, false, None).await.unwrap();
        assert!(plan.warnings.is_empty());
        assert_eq!(plan.targets.len(), 3);
        let online = plan
            .targets
            .iter()
            .find(|target| target.name() == "online-box")
            .unwrap();
        assert_eq!(online.source, NodeSource::Discovered);
        assert_eq!(online.auth, NodeAuthMethod::Tailscale);
        assert_eq!(
            online.host.as_ref().unwrap().endpoint,
            "tcp://100.64.0.4:7412"
        );
        assert!(online.pre_error.is_none());
        assert_eq!(
            online.probe_timeout,
            Some(Duration::from_millis(
                crate::node_config::DEFAULT_DISCOVERY_PROBE_TIMEOUT_MS.into()
            ))
        );
        let offline = plan
            .targets
            .iter()
            .find(|target| target.name() == "offline-box")
            .unwrap();
        assert_eq!(
            offline.pre_error.as_deref(),
            Some("tailscale peer is offline")
        );
    }

    #[tokio::test]
    async fn static_and_discovered_nodes_resolve_like_probe_targets() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"
version = 1
[discovery]
tailscale = true
port = 7412
[[nodes]]
name = "static-box"
endpoint = "tcp://100.64.0.9:7411"
auth = "tailscale"
[[nodes]]
name = "missing-token"
endpoint = "tcp://198.51.100.9:7411"
auth = "token-env"
token_env = "HYPERLATTICE_TEST_TOKEN_THAT_IS_NOT_SET"
"#,
        )
        .unwrap();
        let mut hosts = BTreeMap::new();
        hosts.insert(
            "static-box".to_owned(),
            RemoteHost {
                name: "static-box".into(),
                endpoint: "ssh://registry-shadowed@example.com".into(),
                token: None,
                tailscale: false,
            },
        );
        save(&paths, &hosts).unwrap();
        let peers = vec![TailscaleDiscoveryPeer {
            registry_name: "discovered-box".into(),
            os: Some("linux".into()),
            online: true,
            preferred_ip: Some("100.64.0.10".into()),
        }];
        let cache = encode_tailscale_discovery_cache(chrono::Utc::now(), &peers, None);
        write_tailscale_discovery_cache_bytes(&paths, &cache).unwrap();

        let static_host = resolve(&paths, "static-box").unwrap();
        assert_eq!(static_host.endpoint, "tcp://100.64.0.9:7411");
        assert!(static_host.tailscale);
        let discovered = resolve(&paths, "discovered-box").unwrap();
        assert_eq!(discovered.endpoint, "tcp://100.64.0.10:7412");
        assert!(discovered.tailscale);
        let error = resolve(&paths, "missing-token").unwrap_err().to_string();
        assert!(error.contains("HYPERLATTICE_TEST_TOKEN_THAT_IS_NOT_SET"));

        let stale = encode_tailscale_discovery_cache(
            chrono::Utc::now() - chrono::Duration::seconds(120),
            &peers,
            None,
        );
        write_tailscale_discovery_cache_bytes(&paths, &stale).unwrap();
        assert!(resolve(&paths, "discovered-box").is_err());
    }

    #[tokio::test]
    async fn disabled_discovery_does_not_resolve_cached_peers() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"
version = 1
[discovery]
tailscale = false
port = 7412
"#,
        )
        .unwrap();
        let peers = vec![TailscaleDiscoveryPeer {
            registry_name: "discovered-box".into(),
            os: Some("linux".into()),
            online: true,
            preferred_ip: Some("fd7a:115c:a1e0::10".into()),
        }];
        let cache = encode_tailscale_discovery_cache(chrono::Utc::now(), &peers, None);
        write_tailscale_discovery_cache_bytes(&paths, &cache).unwrap();
        assert!(resolve(&paths, "discovered-box").is_err());
    }

    #[test]
    fn discovery_cache_rejects_expired_and_far_future_snapshots() {
        let now = chrono::Utc::now();
        assert!(discovery_cache_age_valid(now, 15));
        assert!(discovery_cache_age_valid(
            now - chrono::Duration::seconds(14),
            15
        ));
        assert!(!discovery_cache_age_valid(
            now - chrono::Duration::seconds(16),
            15
        ));
        assert!(!discovery_cache_age_valid(
            now + chrono::Duration::seconds(6),
            15
        ));
        assert!(!discovery_cache_age_valid(now, 0));
    }

    #[test]
    fn discovery_diagnostics_are_single_line_and_control_free() {
        let diagnostic = diagnostic_text("  tailscale failed:\u{1b}[31m bad\npeer\tstate  ");
        assert_eq!(diagnostic, "tailscale failed: [31m bad peer state");
        let long = diagnostic_text(&"x".repeat(700));
        assert_eq!(long.len(), 512);
        assert!(long.chars().all(|character| !character.is_control()));
    }

    #[test]
    fn discovery_parser_accepts_null_optional_fields_and_ipv6_only_peers() {
        let peers = parse_tailscale_discovery(
            br#"{"Peer":{"nodekey:1":{"HostName":null,"DNSName":"fallback.tailnet.ts.net.","OS":null,"Online":true,"TailscaleIPs":["fd7a:115c:a1e0::10"],"Unknown":{"nested":["ignored",1]}}}}"#,
        )
        .unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].registry_name, "fallback");
        assert_eq!(peers[0].os, None);
        assert_eq!(peers[0].preferred_ip.as_deref(), Some("fd7a:115c:a1e0::10"));
    }

    #[test]
    fn tcp_endpoints_bracket_ipv6_literals() {
        assert_eq!(
            tcp_endpoint_for_ip("fd7a:115c:a1e0::10", 7411),
            "tcp://[fd7a:115c:a1e0::10]:7411"
        );
        assert_eq!(
            tcp_endpoint_for_ip("100.64.0.10", 7411),
            "tcp://100.64.0.10:7411"
        );
    }

    #[test]
    fn auto_node_constraints_use_declared_repositories_and_providers() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        write_node_cache(
            &paths,
            &[NodeReport {
                name: "declared-builder".into(),
                aliases: Vec::new(),
                endpoint: "tcp://100.64.0.2:7411".into(),
                online: true,
                node: None,
                sessions: Some(0),
                panes: Some(0),
                memory_bytes: Some(1),
                rtt_ms: Some(1.0),
                error: None,
                source: NodeSource::Static,
                auth: NodeAuthMethod::Tailscale,
                declared: Some(DeclaredNodeCapabilities {
                    repositories: vec!["hyperlattice".into()],
                    providers: vec!["codex".into()],
                    max_concurrency: Some(1),
                    ..DeclaredNodeCapabilities::default()
                }),
                cached: false,
                probed_at: Some(chrono::Utc::now()),
            }],
        )
        .unwrap();
        let selected = select_auto_node(&paths, Some("repo=hyperlattice,provider=codex"));
        assert_eq!(selected.host.as_deref(), Some("declared-builder"));
        assert!(!selected.constraint_missing);
        assert!(select_auto_node(&paths, Some("repo=other")).constraint_missing);

        let mut full = read_node_cache_for_test(&paths);
        full[0].sessions = Some(1);
        write_node_cache(&paths, &full).unwrap();
        assert!(
            select_auto_node(&paths, Some("repo=hyperlattice,provider=codex")).constraint_missing
        );
    }

    fn read_node_cache_for_test(paths: &Paths) -> Vec<NodeReport> {
        serde_json::from_slice(&std::fs::read(node_cache_file(paths)).unwrap()).unwrap()
    }

    #[test]
    fn tailscale_discovery_parser_extracts_only_placement_fields() {
        let sample = br#"{
            "Self": {"HostName":"local", "Ignored":{"deep":[1,2,3]}},
            "Peer": {
                "nodekey:one": {
                    "TailscaleIPs": ["fd7a:115c:a1e0::2", "100.64.0.2"],
                    "Online": true,
                    "OS": "linux",
                    "DNSName": "fallback.tailnet.ts.net.",
                    "Tags": ["tag:ignored"],
                    "PeerAPIURL": ["http://unused"]
                },
                "nodekey:two": {
                    "HostName": "Caf\u00e9 Box",
                    "Online": false,
                    "TailscaleIPs": []
                }
            }
        }"#;
        let peers = parse_tailscale_discovery(sample).unwrap();
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].registry_name, "caf-box");
        assert!(!peers[0].online);
        assert_eq!(peers[0].preferred_ip, None);
        assert_eq!(peers[1].registry_name, "fallback");
        assert_eq!(peers[1].os.as_deref(), Some("linux"));
        assert_eq!(peers[1].preferred_ip.as_deref(), Some("100.64.0.2"));
    }

    #[test]
    fn compact_discovery_cache_round_trips_and_rejects_corruption() {
        let fetched_at = chrono::Utc::now();
        let peers = vec![TailscaleDiscoveryPeer {
            registry_name: "builder".into(),
            os: Some("linux".into()),
            online: true,
            preferred_ip: Some("100.64.0.2".into()),
        }];
        let bytes = encode_tailscale_discovery_cache(fetched_at, &peers, Some("warning"));
        let decoded = decode_tailscale_discovery_cache(&bytes).unwrap();
        assert_eq!(
            decoded.fetched_at.timestamp_millis(),
            fetched_at.timestamp_millis()
        );
        assert_eq!(decoded.error, Some("warning"));
        assert_eq!(decoded.peers.len(), 1);
        assert_eq!(decoded.peers[0].registry_name, "builder");
        assert_eq!(decoded.peers[0].preferred_ip, Some("100.64.0.2"));
        let owned = decode_tailscale_discovery_cache_owned(&bytes).unwrap();
        assert_eq!(owned.peers, peers);
        assert!(decode_tailscale_discovery_cache(&bytes[..bytes.len() - 1]).is_none());
        assert!(decode_tailscale_discovery_cache_owned(&bytes[..bytes.len() - 1]).is_none());
        let mut corrupt = bytes.clone();
        corrupt[0] ^= 0xff;
        assert!(decode_tailscale_discovery_cache(&corrupt).is_none());
    }

    #[tokio::test]
    async fn fresh_negative_discovery_cache_avoids_tailscale_execution() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"
version = 1
[discovery]
tailscale = true
cache_seconds = 60
"#,
        )
        .unwrap();
        let cache =
            encode_tailscale_discovery_cache(chrono::Utc::now(), &[], Some("tailscale down"));
        write_tailscale_discovery_cache_bytes(&paths, &cache).unwrap();
        let plan = node_targets(&paths, false, None).await.unwrap();
        assert_eq!(plan.targets.len(), 1);
        assert_eq!(plan.warnings, vec!["tailscale down"]);
    }

    #[test]
    fn tailscale_registry_names_are_valid_and_bounded() {
        assert_eq!(registry_name("Workbox 2"), "workbox-2");
        assert_eq!(registry_name("---"), "tailscale-peer");
        assert!(valid_name(&registry_name("a very/long host name")));
        assert!(registry_name(&"x".repeat(200)).len() <= 64);
    }

    #[test]
    fn compact_registry_names_match_legacy_sanitization() {
        fn legacy(raw: &str) -> String {
            let mut output = String::new();
            let mut last_dash = false;
            for byte in raw.bytes().map(|byte| byte.to_ascii_lowercase()) {
                let valid = byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
                let byte = if valid { byte } else { b'-' };
                if byte == b'-' {
                    if output.is_empty() || last_dash {
                        continue;
                    }
                    last_dash = true;
                } else {
                    last_dash = false;
                }
                if output.len() < 64 {
                    output.push(byte as char);
                }
            }
            while output.ends_with('-') {
                output.pop();
            }
            if output.is_empty() {
                "tailscale-peer".into()
            } else {
                output
            }
        }

        for sample in [
            "",
            "---",
            "Workbox 2",
            "caf\u{e9} box",
            "a very/long host name",
            "name---with----dashes",
            "-leading-and-trailing-",
            "................",
            &"x".repeat(200),
            &format!("{} trailing", "x".repeat(100)),
        ] {
            assert_eq!(compact_registry_name(sample), legacy(sample));
        }
    }

    fn cached_report(name: &str, panes: usize, memory_bytes: u64, age_seconds: i64) -> NodeReport {
        cached_report_with_tags(name, panes, memory_bytes, age_seconds, &[])
    }

    fn cached_report_with_tags(
        name: &str,
        panes: usize,
        memory_bytes: u64,
        age_seconds: i64,
        tags: &[&str],
    ) -> NodeReport {
        NodeReport {
            name: name.into(),
            aliases: Vec::new(),
            endpoint: format!("tcp://{name}:7411"),
            online: true,
            node: Some(hl_mux::model::NodeInfo {
                id: hl_mux::model::NodeId::new(),
                name: name.into(),
                os: "macos".into(),
                arch: "arm64".into(),
                tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            }),
            sessions: Some(1),
            panes: Some(panes),
            memory_bytes: Some(memory_bytes),
            rtt_ms: Some(1.0),
            error: None,
            source: NodeSource::Registry,
            auth: NodeAuthMethod::Unknown,
            declared: None,
            cached: false,
            probed_at: Some(chrono::Utc::now() - chrono::Duration::seconds(age_seconds)),
        }
    }

    #[test]
    fn only_unavailable_speculative_discovered_candidates_are_hidden() {
        let mut report = cached_report("candidate", 1, 128, 0);
        report.source = NodeSource::Discovered;
        report.online = false;
        assert!(!hides_unavailable_discovered_candidate(&report));
        report.node = None;
        assert!(hides_unavailable_discovered_candidate(&report));
        report.online = true;
        assert!(!hides_unavailable_discovered_candidate(&report));
        report.online = false;
        report.source = NodeSource::Registry;
        assert!(!hides_unavailable_discovered_candidate(&report));
        report.source = NodeSource::Static;
        assert!(!hides_unavailable_discovered_candidate(&report));
    }

    #[test]
    fn strict_failures_include_known_nodes_but_not_speculative_candidates() {
        let mut report = cached_report("candidate", 1, 128, 0);
        report.online = false;
        report.source = NodeSource::Discovered;
        assert!(report.strict_failure());
        report.node = None;
        assert!(!report.strict_failure());
        report.source = NodeSource::Registry;
        assert!(report.strict_failure());
        report.online = true;
        assert!(!report.strict_failure());
    }

    #[test]
    fn host_session_cache_preserves_last_online_topology_when_offline() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let report = |online: bool| HostSessionsReport {
            name: "builder".into(),
            aliases: Vec::new(),
            endpoint: "ssh://builder".into(),
            online,
            node: online.then(|| NodeInfo::new("builder")),
            memory_bytes: None,
            sessions: Vec::new(),
            session_revision: 0,
            rtt_ms: online.then_some(1.0),
            error: (!online).then(|| "offline".into()),
            source: NodeSource::Registry,
            auth: NodeAuthMethod::Ssh,
            declared: None,
            cached: false,
            probed_at: Some(chrono::Utc::now()),
        };
        write_host_session_cache(&paths, &[report(true)]).unwrap();
        write_host_session_cache(&paths, &[report(false)]).unwrap();
        let bytes = std::fs::read(host_session_cache_file(&paths)).unwrap();
        let cached: Vec<HostSessionsReport> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(cached.len(), 1);
        assert!(!cached[0].online);
        assert_eq!(cached[0].error.as_deref(), Some("offline"));
        assert!(cached[0].node.is_some());
    }

    #[tokio::test]
    async fn host_session_probe_reuses_unchanged_conditional_session_lists() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let root = paths.data.join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(hl_mux::server::run_server(root.clone(), 4096));
        let client = loop {
            if let Ok(client) = MuxClient::connect_root(&root, false).await {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let spawn = |label: &str| SpawnRequest {
            argv: vec!["sleep".into(), "30".into()],
            cwd: None,
            keep_open: true,
            resume: false,
            shell: None,
            shell_none: true,
            interactive: false,
            env: Vec::new(),
            label: Some(label.into()),
            scrollback: Some(0),
            rows: None,
            cols: None,
            stream_output: false,
        };
        client
            .request(Request::NewSession {
                label: Some("one".into()),
                window_label: None,
                spawn: spawn("one"),
            })
            .await
            .unwrap();

        let first = probe_host_session_reports(&paths, Duration::from_secs(1), 2, false)
            .await
            .unwrap();
        assert_eq!(first[0].sessions.len(), 1);
        assert_ne!(first[0].session_revision, 0);
        write_host_session_cache(&paths, &first).unwrap();
        let mut cached = read_host_session_cache(&paths).unwrap();
        cached[0].sessions[0].label = Some("cached-copy".into());
        write_host_session_cache(&paths, &cached).unwrap();

        let second = probe_host_session_reports(&paths, Duration::from_secs(1), 2, false)
            .await
            .unwrap();
        assert_eq!(
            second[0].sessions[0].label.as_deref(),
            Some("cached-copy"),
            "unchanged conditional list did not reuse the cache"
        );

        client
            .request(Request::NewSession {
                label: Some("two".into()),
                window_label: None,
                spawn: spawn("two"),
            })
            .await
            .unwrap();
        let third = probe_host_session_reports(&paths, Duration::from_secs(1), 2, false)
            .await
            .unwrap();
        assert_eq!(third[0].sessions.len(), 2);
        assert!(
            third[0]
                .sessions
                .iter()
                .any(|session| session.label.as_deref() == Some("one"))
        );
    }

    #[test]
    fn auto_node_prefers_least_loaded_fresh_remote_node() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let reports = vec![
            cached_report("local", 2, 20_000_000, 5),
            cached_report("builder", 0, 30_000_000, 5),
        ];
        std::fs::write(
            paths.data.join("node-cache.json"),
            serde_json::to_vec(&reports).unwrap(),
        )
        .unwrap();
        let selection = select_auto_node(&paths, None);
        assert_eq!(selection.host.as_deref(), Some("builder"));
        assert!(selection.fresh);
    }

    #[test]
    fn auto_node_prefers_local_on_ties_and_ignores_stale_cache() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let reports = vec![
            cached_report("local", 0, 30_000_000, 5),
            cached_report("builder", 0, 10_000_000, 5),
        ];
        std::fs::write(
            paths.data.join("node-cache.json"),
            serde_json::to_vec(&reports).unwrap(),
        )
        .unwrap();
        assert_eq!(select_auto_node(&paths, None).host, None);

        let reports = vec![cached_report("builder", 0, 10_000_000, 3600)];
        std::fs::write(
            paths.data.join("node-cache.json"),
            serde_json::to_vec(&reports).unwrap(),
        )
        .unwrap();
        let selection = select_auto_node(&paths, None);
        assert_eq!(selection.host, None);
        assert!(!selection.fresh);
    }

    #[test]
    fn auto_node_constraints_select_matching_capability_tags() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let reports = vec![
            cached_report_with_tags("local", 0, 20_000_000, 5, &["macos"]),
            cached_report_with_tags("builder", 1, 30_000_000, 5, &["gpu", "linux"]),
        ];
        std::fs::write(
            paths.data.join("node-cache.json"),
            serde_json::to_vec(&reports).unwrap(),
        )
        .unwrap();
        assert_eq!(
            select_auto_node(&paths, Some("gpu")).host.as_deref(),
            Some("builder")
        );
        assert_eq!(
            select_auto_node(&paths, Some("GPU")).host.as_deref(),
            Some("builder")
        );
        assert_eq!(select_auto_node(&paths, Some("macos")).host, None);
        let missing = select_auto_node(&paths, Some("windows"));
        assert!(missing.constraint_missing);
    }

    #[test]
    fn auto_node_constraints_can_require_multiple_tags() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let now = chrono::Utc::now();
        write_node_cache(
            &paths,
            &[
                NodeReport {
                    name: "gpu-only".into(),
                    aliases: Vec::new(),
                    endpoint: "tcp://gpu-only:7411".into(),
                    online: true,
                    node: Some(NodeInfo {
                        id: hl_mux::model::NodeId::new(),
                        name: "gpu-only".into(),
                        os: "linux".into(),
                        arch: "x86_64".into(),
                        tags: vec!["gpu".into(), "linux".into()],
                    }),
                    sessions: Some(0),
                    panes: Some(0),
                    memory_bytes: Some(1),
                    rtt_ms: Some(1.0),
                    error: None,
                    source: NodeSource::Registry,
                    auth: NodeAuthMethod::Unknown,
                    declared: None,
                    cached: false,
                    probed_at: Some(now),
                },
                NodeReport {
                    name: "gpu-heavy".into(),
                    aliases: Vec::new(),
                    endpoint: "tcp://gpu-heavy:7411".into(),
                    online: true,
                    node: Some(NodeInfo {
                        id: hl_mux::model::NodeId::new(),
                        name: "gpu-heavy".into(),
                        os: "linux".into(),
                        arch: "x86_64".into(),
                        tags: vec!["gpu".into(), "heavy".into(), "linux".into()],
                    }),
                    sessions: Some(0),
                    panes: Some(1),
                    memory_bytes: Some(1),
                    rtt_ms: Some(1.0),
                    error: None,
                    source: NodeSource::Registry,
                    auth: NodeAuthMethod::Unknown,
                    declared: None,
                    cached: false,
                    probed_at: Some(now),
                },
            ],
        )
        .unwrap();
        assert_eq!(
            select_auto_node(&paths, Some("gpu,heavy")).host.as_deref(),
            Some("gpu-heavy")
        );
        assert_eq!(
            select_auto_node(&paths, Some("os=linux")).host.as_deref(),
            Some("gpu-only")
        );
        assert_eq!(
            select_auto_node(&paths, Some("arch=x86_64"))
                .host
                .as_deref(),
            Some("gpu-only")
        );
        assert_eq!(
            select_auto_node(&paths, Some("tag=heavy,os=linux,arch=x86_64"))
                .host
                .as_deref(),
            Some("gpu-heavy")
        );
        assert!(select_auto_node(&paths, Some("os=macos")).constraint_missing);
    }

    #[test]
    fn auto_node_deduplicates_registrations_for_the_same_node_identity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let local = cached_report("local", 4, 20_000_000, 5);
        let mut alias = cached_report("builder", 0, 10_000_000, 5);
        alias.node.as_mut().unwrap().id = local.node.as_ref().unwrap().id.clone();
        let reports = vec![local, alias];
        std::fs::write(
            paths.data.join("node-cache.json"),
            serde_json::to_vec(&reports).unwrap(),
        )
        .unwrap();
        assert_eq!(select_auto_node(&paths, None).host, None);
    }
}

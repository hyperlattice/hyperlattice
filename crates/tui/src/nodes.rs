use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Context as _, Result, bail, eyre};
use hl_core::{NodeCapabilities, NodeId, NodeName, NodeRecord, NodeSource, valid_node_name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

const CACHE_VERSION: u8 = 1;
const DEFAULT_CACHE_TTL_MS: u64 = 15_000;
const DEFAULT_TIMEOUT_MS: u64 = 3_000;

#[derive(Debug, Subcommand)]
pub enum NodesCommand {
    #[command(about = "Write an annotated nodes.toml starter configuration")]
    Init {
        #[arg(long, help = "Replace an existing nodes.toml")]
        force: bool,
    },
    #[command(
        visible_alias = "list",
        about = "List static and Tailscale-discovered nodes"
    )]
    Ls {
        #[arg(long)]
        json: bool,
        #[arg(long, help = "Ignore a fresh cache and query Tailscale again")]
        refresh: bool,
        #[arg(long, help = "Use only static configuration and cached discovery")]
        offline: bool,
    },
    #[command(about = "Discover Tailscale peers and update the offline node cache")]
    Discover {
        #[arg(long)]
        json: bool,
        #[arg(long, help = "Use the cache when it is still fresh")]
        cached: bool,
        #[arg(long, default_value_t = DEFAULT_TIMEOUT_MS)]
        timeout_ms: u64,
    },
    #[command(about = "Show one node in detail")]
    Show {
        node: String,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        refresh: bool,
        #[arg(long)]
        offline: bool,
    },
    #[command(about = "Probe a peer with Tailscale whois before trusting it")]
    Auth {
        node: String,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value_t = DEFAULT_TIMEOUT_MS)]
        timeout_ms: u64,
    },
    #[command(about = "Delete the cached Tailscale discovery snapshot")]
    ClearCache,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct NodesFile {
    discovery: DiscoveryConfig,
    #[serde(rename = "node")]
    nodes: Vec<StaticNodeConfig>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DiscoveryConfig {
    tag: Option<String>,
    include_self: Option<bool>,
    cache_ttl_ms: Option<u64>,
}

impl DiscoveryConfig {
    fn include_self(&self) -> bool {
        self.include_self.unwrap_or(true)
    }

    fn cache_ttl(&self) -> Duration {
        Duration::from_millis(self.cache_ttl_ms.unwrap_or(DEFAULT_CACHE_TTL_MS))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StaticNodeConfig {
    name: String,
    id: Option<String>,
    endpoint: Option<String>,
    addresses: Vec<String>,
    dns_name: Option<String>,
    os: Option<String>,
    arch: Option<String>,
    tags: Vec<String>,
    repos: Vec<String>,
    local: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DiscoveryCache {
    version: u8,
    captured_at: chrono::DateTime<chrono::Utc>,
    nodes: Vec<NodeRecord>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheState {
    Hit,
    Refreshed,
    Stale,
    Miss,
    Offline,
}

#[derive(Clone, Debug, Serialize)]
pub struct CacheReport {
    pub state: CacheState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NodesReport {
    pub generated_at: chrono::DateTime<chrono::Utc>,
    pub cache: CacheReport,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub nodes: Vec<NodeRecord>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PeerAuthReport {
    pub target: String,
    pub address: String,
    pub recognized_by_tailscale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_tailnet: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_login: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tailnet: Option<String>,
    pub decision: String,
}

#[derive(Clone, Debug)]
struct DiscoveryOutcome {
    nodes: Vec<NodeRecord>,
    cache: CacheReport,
    warnings: Vec<String>,
}

pub fn nodes_file(paths: &Paths) -> PathBuf {
    paths.config.join("nodes.toml")
}

fn cache_file(paths: &Paths) -> PathBuf {
    paths.data.join("nodes-cache.json")
}

pub async fn run(paths: &Paths, command: NodesCommand) -> Result<()> {
    match command {
        NodesCommand::Init { force } => init_config(paths, force),
        NodesCommand::Ls {
            json,
            refresh,
            offline,
        } => {
            let report = build_report(paths, refresh, offline, DEFAULT_TIMEOUT_MS).await?;
            print_nodes_report(&report, json)
        }
        NodesCommand::Discover {
            json,
            cached,
            timeout_ms,
        } => {
            let report = build_report(paths, !cached, false, timeout_ms).await?;
            print_nodes_report(&report, json)
        }
        NodesCommand::Show {
            node,
            json,
            refresh,
            offline,
        } => {
            let report = build_report(paths, refresh, offline, DEFAULT_TIMEOUT_MS).await?;
            let Some(node) = find_node(&report.nodes, &node) else {
                bail!(
                    "node not found: {node}. Run `hyperlattice nodes ls` or add it to {}",
                    nodes_file(paths).display()
                );
            };
            if json {
                println!("{}", serde_json::to_string_pretty(node)?);
            } else {
                print_node_detail(node);
            }
            Ok(())
        }
        NodesCommand::Auth {
            node,
            json,
            timeout_ms,
        } => {
            let report = build_report(paths, false, false, timeout_ms).await?;
            let address = resolve_auth_address(&report.nodes, &node)?;
            let mut auth = probe_auth(&node, &address, timeout_ms).await?;
            let local_tailnet = report
                .nodes
                .iter()
                .find(|node| node.local)
                .and_then(|node| node.dns_name.as_deref())
                .and_then(tailnet_suffix);
            let peer_tailnet = auth.node_name.as_deref().and_then(tailnet_suffix);
            auth.same_tailnet = match (local_tailnet, peer_tailnet) {
                (Some(local), Some(peer)) => Some(local == peer),
                _ => None,
            };
            auth.tailnet = peer_tailnet.map(str::to_owned);
            auth.decision = if auth.recognized_by_tailscale && auth.same_tailnet != Some(false) {
                "allow".to_owned()
            } else {
                "deny".to_owned()
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&auth)?);
            } else {
                print_auth_report(&auth);
            }
            Ok(())
        }
        NodesCommand::ClearCache => {
            let path = cache_file(paths);
            match std::fs::remove_file(&path) {
                Ok(()) => println!("cleared {}", path.display()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    println!("cache already empty")
                }
                Err(error) => return Err(error).context("could not remove node discovery cache"),
            }
            Ok(())
        }
    }
}

fn init_config(paths: &Paths, force: bool) -> Result<()> {
    let path = nodes_file(paths);
    if path.exists() && !force {
        bail!(
            "{} already exists; pass --force to replace it",
            path.display()
        );
    }
    std::fs::create_dir_all(&paths.config)?;
    write_private(&path, CONFIG_TEMPLATE.as_bytes())?;
    println!("wrote {}", path.display());
    Ok(())
}

const CONFIG_TEMPLATE: &str = r#"# Hyperlattice distributed-node configuration.
# Static entries are authoritative for endpoints and user-declared capabilities.
# Tailscale discovery merges live addresses/online state into entries with the same name.

[discovery]
# Only include peers carrying this Tailscale tag. Remove or comment out to include every peer.
# tag = "tag:hyperlattice"
include_self = true
cache_ttl_ms = 15000

# [[node]]
# name = "workbox-2"
# endpoint = "ssh://workbox-2/127.0.0.1:7411"
# addresses = ["100.64.0.2"]
# os = "linux"
# arch = "x86_64"
# tags = ["heavy", "linux"]
# repos = ["hyperlattice"]
"#;

async fn build_report(
    paths: &Paths,
    refresh: bool,
    offline: bool,
    timeout_ms: u64,
) -> Result<NodesReport> {
    let config = load_config(paths)?;
    let static_nodes = parse_static_nodes(&config)?;
    let discovery = load_discovery(
        paths,
        &config.discovery,
        refresh,
        offline,
        Duration::from_millis(timeout_ms),
    )
    .await?;
    Ok(NodesReport {
        generated_at: chrono::Utc::now(),
        cache: discovery.cache,
        warnings: discovery.warnings,
        nodes: merge_nodes(&static_nodes, &discovery.nodes),
    })
}

fn print_nodes_report(report: &NodesReport, json: bool) -> Result<()> {
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    if report.nodes.is_empty() {
        println!(
            "no nodes found; run `hyperlattice nodes init` and add static nodes or join a Tailscale tailnet"
        );
        return Ok(());
    }
    println!("NAME\tSTATE\tSOURCE\tADDRESS\tENDPOINT\tTAGS");
    for node in &report.nodes {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            clean(&node.name.0),
            node_state(node),
            sources(node),
            clean(node.addresses.first().map_or("-", String::as_str)),
            clean(node.endpoint.as_deref().unwrap_or("-")),
            clean(&node.capabilities.tags.join(",")),
        );
    }
    Ok(())
}

fn print_node_detail(node: &NodeRecord) {
    println!("name: {}", clean(&node.name.0));
    println!("id: {}", clean(&node.id.0));
    println!("state: {}", node_state(node));
    println!("sources: {}", sources(node));
    println!("local: {}", node.local);
    println!(
        "addresses: {}",
        if node.addresses.is_empty() {
            "-".into()
        } else {
            clean(&node.addresses.join(", "))
        }
    );
    println!("dns: {}", clean(node.dns_name.as_deref().unwrap_or("-")));
    println!(
        "endpoint: {}",
        clean(node.endpoint.as_deref().unwrap_or("-"))
    );
    println!(
        "os: {}",
        clean(node.capabilities.os.as_deref().unwrap_or("-"))
    );
    println!(
        "arch: {}",
        clean(node.capabilities.arch.as_deref().unwrap_or("-"))
    );
    println!("tags: {}", clean(&node.capabilities.tags.join(", ")));
    println!("repos: {}", clean(&node.capabilities.repos.join(", ")));
}

fn print_auth_report(report: &PeerAuthReport) {
    println!("target: {}", clean(&report.target));
    println!("address: {}", clean(&report.address));
    println!("recognized: {}", report.recognized_by_tailscale);
    println!(
        "same-tailnet: {}",
        report
            .same_tailnet
            .map_or("unknown".into(), |same| same.to_string())
    );
    println!(
        "node: {}",
        clean(report.node_name.as_deref().unwrap_or("-"))
    );
    println!(
        "user: {}",
        clean(report.user_login.as_deref().unwrap_or("-"))
    );
    println!("decision: {}", report.decision);
}

fn node_state(node: &NodeRecord) -> &'static str {
    match node.online {
        Some(true) => "online",
        Some(false) => "offline",
        None => "unknown",
    }
}

fn sources(node: &NodeRecord) -> String {
    node.sources
        .iter()
        .map(|source| match source {
            NodeSource::Static => "static",
            NodeSource::Tailscale => "tailscale",
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_control() {
                '�'
            } else {
                character
            }
        })
        .collect()
}

fn load_config(paths: &Paths) -> Result<NodesFile> {
    let path = nodes_file(paths);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(NodesFile::default());
        }
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()));
        }
    };
    toml::from_slice(&bytes).with_context(|| format!("invalid {}", path.display()))
}

fn parse_static_nodes(config: &NodesFile) -> Result<Vec<NodeRecord>> {
    let mut by_name = BTreeMap::new();
    for node in &config.nodes {
        if !valid_node_name(&node.name) {
            bail!(
                "invalid node name {:?}: use 1-64 ASCII letters, digits, '.', '_' or '-'",
                node.name
            );
        }
        if by_name.insert(node.name.to_ascii_lowercase(), ()).is_some() {
            bail!("duplicate node name {:?}", node.name);
        }
    }
    let nodes = config
        .nodes
        .iter()
        .map(static_node)
        .collect::<Result<Vec<_>>>()?;
    let mut by_id = BTreeMap::new();
    for node in &nodes {
        if by_id.insert(node.id.0.clone(), ()).is_some() {
            bail!("duplicate node id {:?}", node.id.0);
        }
    }
    Ok(nodes)
}

fn static_node(node: &StaticNodeConfig) -> Result<NodeRecord> {
    let id = match &node.id {
        Some(id) => {
            validate_opaque("node id", id, 256)?;
            id.clone()
        }
        None => format!("static:{}", node.name.to_ascii_lowercase()),
    };
    let mut record = NodeRecord::new(
        NodeId::new(id),
        NodeName::new(node.name.clone()),
        NodeSource::Static,
    );
    if let Some(endpoint) = &node.endpoint {
        validate_endpoint(endpoint)?;
        record.endpoint = Some(endpoint.clone());
    }
    for address in &node.addresses {
        validate_opaque("node address", address, 255)?;
    }
    record.addresses = sorted_unique(node.addresses.clone());
    if let Some(dns_name) = &node.dns_name {
        validate_opaque("node DNS name", dns_name, 255)?;
        record.dns_name = Some(dns_name.clone());
    }
    for tag in &node.tags {
        validate_tag(tag)?;
    }
    for repo in &node.repos {
        validate_opaque("repo capability", repo, 128)?;
    }
    if let Some(os) = &node.os {
        validate_opaque("os capability", os, 64)?;
    }
    if let Some(arch) = &node.arch {
        validate_opaque("arch capability", arch, 64)?;
    }
    record.capabilities = NodeCapabilities {
        os: node.os.clone(),
        arch: node.arch.clone(),
        tags: sorted_unique(node.tags.clone()),
        repos: sorted_unique(node.repos.clone()),
    };
    record.local = node.local;
    Ok(record)
}

fn validate_endpoint(endpoint: &str) -> Result<()> {
    validate_opaque("node endpoint", endpoint, 512)?;
    if endpoint.starts_with("ssh://") {
        hl_mux::client::validate_ssh_endpoint(endpoint)?;
        return Ok(());
    }
    let Some(rest) = endpoint.strip_prefix("tcp://") else {
        bail!("node endpoints must start with ssh:// or tcp://");
    };
    if rest.is_empty()
        || !rest.rsplit_once(':').is_some_and(|(host, port)| {
            !host.is_empty() && !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        bail!("tcp node endpoints must look like tcp://host:port");
    }
    Ok(())
}

fn validate_opaque(label: &str, value: &str, max: usize) -> Result<()> {
    if value.is_empty()
        || value.len() > max
        || value.chars().any(|character| {
            character.is_control() || character.is_whitespace() || character == '\u{7f}'
        })
    {
        bail!("invalid {label}: use 1-{max} printable characters without whitespace");
    }
    Ok(())
}

fn validate_tag(tag: &str) -> Result<()> {
    if tag.is_empty()
        || tag.len() > 64
        || !tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        bail!("invalid node tag {tag:?}");
    }
    Ok(())
}

fn sorted_unique(mut values: Vec<String>) -> Vec<String> {
    values.sort_unstable();
    values.dedup();
    values
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TailscaleStatus {
    #[serde(rename = "Self")]
    self_node: Option<TailscalePeer>,
    #[serde(rename = "Peer")]
    peers: BTreeMap<String, TailscalePeer>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct TailscalePeer {
    #[serde(rename = "ID")]
    id: Option<serde_json::Value>,
    #[serde(rename = "StableID")]
    stable_id: Option<serde_json::Value>,
    #[serde(rename = "PublicKey")]
    public_key: Option<String>,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "HostName")]
    host_name: Option<String>,
    #[serde(rename = "DNSName")]
    dns_name: Option<String>,
    #[serde(rename = "OS")]
    os: Option<String>,
    #[serde(rename = "Arch")]
    arch: Option<String>,
    #[serde(rename = "TailscaleIPs")]
    addresses: Vec<String>,
    #[serde(rename = "Tags")]
    tags: Option<Vec<String>>,
    #[serde(rename = "Online")]
    online: Option<bool>,
    #[serde(rename = "LastSeen")]
    last_seen: Option<String>,
}

pub fn parse_tailscale_status(bytes: &[u8], required_tag: Option<&str>) -> Result<Vec<NodeRecord>> {
    parse_tailscale_status_with_self(bytes, required_tag, true)
}

pub fn parse_tailscale_status_with_self(
    bytes: &[u8],
    required_tag: Option<&str>,
    include_self: bool,
) -> Result<Vec<NodeRecord>> {
    if let Some(tag) = required_tag {
        validate_tag(tag)?;
    }
    let status: TailscaleStatus = serde_json::from_slice(bytes)
        .context("tailscale status --json did not return valid JSON")?;
    let mut nodes = Vec::new();
    if include_self
        && let Some(peer) = &status.self_node
        && let Some(node) = tailscale_node("self", peer, true, None)
    {
        nodes.push(node);
    }
    for (key, peer) in &status.peers {
        if let Some(node) = tailscale_node(key, peer, false, required_tag) {
            nodes.push(node);
        }
    }
    nodes.sort_by(|left, right| {
        left.name
            .0
            .to_ascii_lowercase()
            .cmp(&right.name.0.to_ascii_lowercase())
    });
    Ok(nodes)
}

fn tailscale_node(
    key: &str,
    peer: &TailscalePeer,
    local: bool,
    required_tag: Option<&str>,
) -> Option<NodeRecord> {
    let tags = sorted_unique(peer.tags.clone().unwrap_or_default());
    if required_tag.is_some_and(|required| !tags.iter().any(|tag| tag == required)) {
        return None;
    }
    let name = peer
        .dns_name
        .as_deref()
        .or(peer.host_name.as_deref())
        .or(peer.name.as_deref())
        .and_then(normalize_node_name)?;
    let id = peer
        .stable_id
        .as_ref()
        .and_then(json_string)
        .or_else(|| peer.id.as_ref().and_then(json_string))
        .or_else(|| peer.public_key.clone())
        .unwrap_or_else(|| key.to_owned());
    let mut node = NodeRecord::new(NodeId::new(id), NodeName::new(name), NodeSource::Tailscale);
    node.addresses = sorted_unique(
        peer.addresses
            .iter()
            .filter(|address| validate_opaque("Tailscale address", address, 255).is_ok())
            .cloned()
            .collect(),
    );
    node.dns_name = peer
        .dns_name
        .as_deref()
        .map(|name| name.trim_end_matches('.'))
        .filter(|dns| !dns.is_empty())
        .map(str::to_owned);
    node.capabilities.os = peer.os.clone();
    node.capabilities.arch = peer.arch.clone();
    node.capabilities.tags = tags;
    node.online = peer.online.or(local.then_some(true));
    node.local = local;
    node.last_seen = peer
        .last_seen
        .as_deref()
        .and_then(|seen| chrono::DateTime::parse_from_rfc3339(seen).ok())
        .map(|seen| seen.with_timezone(&chrono::Utc));
    Some(node)
}

fn json_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) if !text.is_empty() => Some(text.clone()),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn normalize_node_name(value: &str) -> Option<String> {
    let first = value.trim_end_matches('.').split('.').next()?;
    let mut normalized = String::new();
    for character in first.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
            normalized.push(character.to_ascii_lowercase());
        } else {
            normalized.push('-');
        }
    }
    let normalized = normalized.trim_matches('-');
    valid_node_name(normalized).then(|| normalized.to_owned())
}

pub fn merge_nodes(static_nodes: &[NodeRecord], discovered: &[NodeRecord]) -> Vec<NodeRecord> {
    let mut merged: Vec<NodeRecord> = static_nodes.to_vec();
    for discovered_node in discovered {
        let index = merged.iter().position(|node| {
            node.id == discovered_node.id
                || node.name.0.eq_ignore_ascii_case(&discovered_node.name.0)
                || node.dns_name.as_deref().is_some_and(|dns| {
                    discovered_node
                        .dns_name
                        .as_deref()
                        .is_some_and(|other| dns.eq_ignore_ascii_case(other))
                })
        });
        if let Some(index) = index {
            if merged[index].id.0.starts_with("static:") {
                merged[index].id = discovered_node.id.clone();
            }
            merged[index].merge(discovered_node);
        } else {
            merged.push(discovered_node.clone());
        }
    }
    merged.sort_by(|left, right| {
        left.name
            .0
            .to_ascii_lowercase()
            .cmp(&right.name.0.to_ascii_lowercase())
    });
    merged
}

async fn load_discovery(
    paths: &Paths,
    config: &DiscoveryConfig,
    refresh: bool,
    offline: bool,
    command_timeout: Duration,
) -> Result<DiscoveryOutcome> {
    let path = cache_file(paths);
    let mut warnings = Vec::new();
    let cache = match read_cache(&path) {
        Ok(cache) => cache,
        Err(error) => {
            warnings.push(format!(
                "ignoring unreadable node discovery cache {}: {error}",
                path.display()
            ));
            None
        }
    };
    let now = chrono::Utc::now();
    let ttl = config.cache_ttl();
    let fresh = cache.as_ref().is_some_and(|cache| {
        let age = now
            .signed_duration_since(cache.captured_at)
            .num_milliseconds();
        age >= 0 && age <= ttl.as_millis() as i64
    });
    if offline {
        return Ok(cache_outcome(cache, CacheState::Offline, warnings));
    }
    if fresh && !refresh {
        return Ok(cache_outcome(cache, CacheState::Hit, warnings));
    }
    match discover_tailscale(config, command_timeout).await {
        Ok(nodes) => {
            let captured_at = chrono::Utc::now();
            if let Err(error) = write_cache(&path, &nodes, captured_at) {
                warnings.push(format!(
                    "discovery succeeded but cache write failed: {error}"
                ));
                return Ok(DiscoveryOutcome {
                    nodes,
                    cache: CacheReport {
                        state: CacheState::Miss,
                        captured_at: Some(captured_at),
                        age_ms: Some(0),
                    },
                    warnings,
                });
            }
            Ok(DiscoveryOutcome {
                nodes,
                cache: CacheReport {
                    state: CacheState::Refreshed,
                    captured_at: Some(captured_at),
                    age_ms: Some(0),
                },
                warnings,
            })
        }
        Err(error) => {
            if let Some(cache) = cache {
                let age_ms = cache_age_ms(cache.captured_at);
                warnings.push(format!(
                    "Tailscale discovery failed; using cached nodes from {} ({error})",
                    cache.captured_at
                ));
                return Ok(DiscoveryOutcome {
                    nodes: cache.nodes,
                    cache: CacheReport {
                        state: CacheState::Stale,
                        captured_at: Some(cache.captured_at),
                        age_ms,
                    },
                    warnings,
                });
            }
            Err(error)
        }
    }
}

fn cache_age_ms(captured_at: chrono::DateTime<chrono::Utc>) -> Option<u64> {
    u64::try_from(
        chrono::Utc::now()
            .signed_duration_since(captured_at)
            .num_milliseconds(),
    )
    .ok()
}

fn cache_outcome(
    cache: Option<DiscoveryCache>,
    state: CacheState,
    warnings: Vec<String>,
) -> DiscoveryOutcome {
    match cache {
        Some(cache) => {
            let age_ms = cache_age_ms(cache.captured_at);
            DiscoveryOutcome {
                nodes: cache.nodes,
                cache: CacheReport {
                    state,
                    captured_at: Some(cache.captured_at),
                    age_ms,
                },
                warnings,
            }
        }
        None => DiscoveryOutcome {
            nodes: Vec::new(),
            cache: CacheReport {
                state: if state == CacheState::Offline {
                    CacheState::Offline
                } else {
                    CacheState::Miss
                },
                captured_at: None,
                age_ms: None,
            },
            warnings,
        },
    }
}

fn read_cache(path: &Path) -> Result<Option<DiscoveryCache>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("could not read node discovery cache {}", path.display())
            });
        }
    };
    let cache: DiscoveryCache = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid node discovery cache {}", path.display()))?;
    if cache.version != CACHE_VERSION {
        return Ok(None);
    }
    Ok(Some(cache))
}

fn write_cache(
    path: &Path,
    nodes: &[NodeRecord],
    captured_at: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let cache = DiscoveryCache {
        version: CACHE_VERSION,
        captured_at,
        nodes: nodes.to_vec(),
    };
    write_private(path, &serde_json::to_vec(&cache)?)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("tmp")
    ));
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

async fn discover_tailscale(
    config: &DiscoveryConfig,
    command_timeout: Duration,
) -> Result<Vec<NodeRecord>> {
    let output = run_tailscale(&["status", "--json"], command_timeout).await?;
    parse_tailscale_status_with_self(&output, config.tag.as_deref(), config.include_self())
}

async fn run_tailscale(args: &[&str], command_timeout: Duration) -> Result<Vec<u8>> {
    let output = timeout(command_timeout, Command::new("tailscale").args(args).output())
        .await
        .map_err(|_| {
            eyre!(
                "tailscale {} timed out after {}ms",
                args.join(" "),
                command_timeout.as_millis()
            )
        })?
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                eyre!(
                    "tailscale CLI not found; install Tailscale or configure static nodes with `hyperlattice nodes init`"
                )
            } else {
                eyre!("could not run tailscale {}: {error}", args.join(" "))
            }
        })?;
    if !output.status.success() {
        bail!(
            "tailscale {} failed: {}",
            args.join(" "),
            clean(&String::from_utf8_lossy(&output.stderr))
        );
    }
    Ok(output.stdout)
}

fn find_node<'a>(nodes: &'a [NodeRecord], target: &str) -> Option<&'a NodeRecord> {
    nodes.iter().find(|node| {
        node.name.0.eq_ignore_ascii_case(target)
            || node.id.0 == target
            || node
                .dns_name
                .as_deref()
                .is_some_and(|dns| dns.eq_ignore_ascii_case(target.trim_end_matches('.')))
            || node.addresses.iter().any(|address| address == target)
    })
}

fn resolve_auth_address(nodes: &[NodeRecord], target: &str) -> Result<String> {
    if target.parse::<IpAddr>().is_ok() {
        return Ok(target.to_owned());
    }
    if let Some(node) = find_node(nodes, target) {
        if let Some(address) = node.addresses.first() {
            return Ok(address.clone());
        }
        if let Some(dns) = &node.dns_name {
            return Ok(dns.clone());
        }
        bail!("node {target} has no Tailscale address to probe");
    }
    validate_opaque("auth target", target, 255)?;
    Ok(target.trim_end_matches('.').to_owned())
}

async fn probe_auth(target: &str, address: &str, timeout_ms: u64) -> Result<PeerAuthReport> {
    let output = run_tailscale(&["whois", address], Duration::from_millis(timeout_ms)).await?;
    let whois = parse_whois(&output)?;
    Ok(PeerAuthReport {
        target: target.to_owned(),
        address: address.to_owned(),
        recognized_by_tailscale: true,
        same_tailnet: None,
        node_name: whois.node_name,
        user_login: whois.user_login,
        tailnet: None,
        decision: "unknown".into(),
    })
}

pub struct WhoisInfo {
    pub node_name: Option<String>,
    pub user_login: Option<String>,
}

pub fn parse_whois(bytes: &[u8]) -> Result<WhoisInfo> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).context("tailscale whois did not return valid JSON")?;
    let node = value.get("Node").unwrap_or(&value);
    let node_name = ["Name", "DNSName", "HostName"]
        .iter()
        .find_map(|key| node.get(*key).and_then(json_value_str))
        .map(|name| name.trim_end_matches('.'))
        .map(str::to_owned);
    let user_login = value
        .get("UserProfile")
        .and_then(|user| user.get("LoginName"))
        .and_then(json_value_str)
        .map(str::to_owned);
    Ok(WhoisInfo {
        node_name,
        user_login,
    })
}

fn json_value_str(value: &serde_json::Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn tailnet_suffix(dns_name: &str) -> Option<&str> {
    let trimmed = dns_name.trim_end_matches('.');
    trimmed.split_once('.').map(|(_, suffix)| suffix)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &[u8] = br#"{
      "Self": {
        "ID": "n-self",
        "StableID": "stable-self",
        "HostName": "Laptop",
        "DNSName": "laptop.tail1234.ts.net.",
        "OS": "linux",
        "TailscaleIPs": ["100.64.0.1"],
        "Tags": ["tag:hyperlattice"],
        "Online": true
      },
      "Peer": {
        "nodekey:peer": {
          "ID": "n-peer",
          "StableID": "stable-peer",
          "HostName": "workbox-2",
          "DNSName": "workbox-2.tail1234.ts.net.",
          "OS": "linux",
          "TailscaleIPs": ["100.64.0.2", "fd7a:115c:a1e0::2"],
          "Tags": ["tag:hyperlattice", "tag:gpu"],
          "Online": true,
          "LastSeen": "2026-12-12T05:00:00Z"
        },
        "nodekey:untagged": {
          "ID": "n-other",
          "HostName": "other",
          "DNSName": "other.tail1234.ts.net.",
          "TailscaleIPs": ["100.64.0.3"],
          "Online": false
        }
      }
    }"#;

    #[test]
    fn tailscale_status_parses_self_peers_capabilities_and_online_state() {
        let nodes = parse_tailscale_status(STATUS, None).unwrap();
        assert_eq!(nodes.len(), 3);
        let laptop = nodes.iter().find(|node| node.name.0 == "laptop").unwrap();
        assert!(laptop.local);
        assert_eq!(laptop.id.0, "stable-self");
        let peer = nodes
            .iter()
            .find(|node| node.name.0 == "workbox-2")
            .unwrap();
        assert_eq!(peer.addresses[0], "100.64.0.2");
        assert_eq!(peer.capabilities.os.as_deref(), Some("linux"));
        assert_eq!(peer.online, Some(true));
    }

    #[test]
    fn tailscale_tag_filter_excludes_untagged_peers() {
        let nodes = parse_tailscale_status(STATUS, Some("tag:hyperlattice")).unwrap();
        assert_eq!(nodes.len(), 2);
        assert!(!nodes.iter().any(|node| node.name.0 == "other"));
    }

    #[test]
    fn static_config_parse_validates_and_preserves_capabilities() {
        let config: NodesFile = toml::from_str(
            r##"
            [discovery]
            tag = "tag:hyperlattice"
            cache_ttl_ms = 42

            [[node]]
            name = "builder"
            endpoint = "ssh://builder/127.0.0.1:7411"
            addresses = ["100.64.0.2"]
            os = "linux"
            arch = "x86_64"
            tags = ["heavy", "linux"]
            repos = ["hyperlattice"]
            "##,
        )
        .unwrap();
        let nodes = parse_static_nodes(&config).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id.0, "static:builder");
        assert_eq!(nodes[0].capabilities.tags, vec!["heavy", "linux"]);
        assert_eq!(config.discovery.cache_ttl(), Duration::from_millis(42));
    }

    #[test]
    fn merging_prefers_static_identity_but_gets_live_tailscale_state() {
        let configured = static_node(&StaticNodeConfig {
            name: "builder".into(),
            endpoint: Some("ssh://builder".into()),
            tags: vec!["heavy".into()],
            ..StaticNodeConfig::default()
        })
        .unwrap();
        let nodes = parse_tailscale_status(STATUS, None).unwrap();
        let mut discovered = nodes
            .into_iter()
            .find(|node| node.name.0 == "workbox-2")
            .unwrap();
        discovered.name = NodeName::new("builder");
        let merged = merge_nodes(&[configured], &[discovered]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].endpoint.as_deref(), Some("ssh://builder"));
        assert_eq!(merged[0].id.0, "stable-peer");
        assert_eq!(
            merged[0].sources,
            vec![NodeSource::Static, NodeSource::Tailscale]
        );
        assert_eq!(merged[0].online, Some(true));
    }

    #[test]
    fn whois_json_extracts_node_and_user_identity() {
        let whois = parse_whois(
            br#"{
              "Node": {"Name": "workbox-2.tail1234.ts.net."},
              "UserProfile": {"LoginName": "roy@github"}
            }"#,
        )
        .unwrap();
        assert_eq!(
            whois.node_name.as_deref(),
            Some("workbox-2.tail1234.ts.net")
        );
        assert_eq!(whois.user_login.as_deref(), Some("roy@github"));
        assert_eq!(
            tailnet_suffix(whois.node_name.as_deref().unwrap()),
            Some("tail1234.ts.net")
        );
    }

    #[test]
    fn invalid_static_nodes_are_rejected() {
        for toml_text in [
            r#"[[node]]
               name = "two words""#,
            r#"[[node]]
               name = "builder"
               endpoint = "https://example.com""#,
            r#"[[node]]
               name = "builder"
               tags = ["bad tag"]"#,
        ] {
            let config: NodesFile = toml::from_str(toml_text).unwrap();
            assert!(parse_static_nodes(&config).is_err(), "{toml_text}");
        }
    }

    #[test]
    fn cache_round_trip_uses_owner_only_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nodes-cache.json");
        let node = NodeRecord::new(
            NodeId::new("node"),
            NodeName::new("builder"),
            NodeSource::Tailscale,
        );
        write_cache(&path, &[node], chrono::Utc::now()).unwrap();
        let cache = read_cache(&path).unwrap().unwrap();
        assert_eq!(cache.nodes.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}

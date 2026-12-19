use crate::node_config::{
    ConfiguredNode, DeclaredNodeCapabilities, DiscoveryConfig, NODES_FILE_NAME,
    NODES_FILE_TEMPLATE, NodeAuthMethod, NodeSource, NodesFile, effective_auth, parse_nodes_file,
    valid_node_name, validate_endpoint,
};
use crate::paths::Paths;
use bincode::Options as _;
use clap::Subcommand;
use compact_str::CompactString;
use eyre::{Result, bail, eyre};
use hl_mux::client::MuxClient;
use hl_mux::model::{NodeInfo, SessionInfo};
#[cfg(test)]
use hl_mux::wire::SpawnRequest;
use hl_mux::wire::{NodeStatus, Request, Response, ServerStatus};
use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned, ser::SerializeSeq};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, Write as _};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteHost {
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_endpoint: Option<String>,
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
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long = "repo")]
        repos: Vec<String>,
        #[arg(long, value_name = "ENDPOINT")]
        engine_endpoint: Option<String>,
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
        #[arg(long, help = "Include unreachable speculative Tailscale candidates")]
        all: bool,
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
        #[arg(long, help = "Print the last discovery without invoking tailscale")]
        cached: bool,
        #[arg(
            long,
            value_name = "DURATION",
            conflicts_with = "cached",
            help = "Reuse a discovery cache younger than this duration before invoking tailscale"
        )]
        cache_max_age: Option<String>,
    },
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
    #[command(
        visible_alias = "list",
        about = "List nodes.toml entries without probing them"
    )]
    Ls {
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
    #[command(about = "Explain automatic node placement without spawning")]
    Plan {
        #[arg(
            long = "require",
            value_name = "CONSTRAINT",
            help = "Placement requirement such as tag:gpu, repo:owner/repo, provider:codex, os:linux, or arch:x86_64"
        )]
        requirements: Vec<String>,
        #[arg(long, help = "Print machine-readable JSON")]
        json: bool,
    },
}

fn print_nodes_config_listing(file: &NodesFile, exists: bool, json: bool) -> Result<()> {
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
                "configured": exists,
                "discovery": file.discovery,
                "nodes": file.nodes,
                "auth": auth,
            }))?
        );
        return Ok(());
    }
    if !exists {
        println!("no nodes.toml configured");
        return Ok(());
    }
    println!("NAME\tENDPOINT\tAUTH\tTAGS\tREPOSITORIES\tPROVIDERS\tMAX\tSTATE");
    for (node, auth) in file.nodes.iter().zip(auth) {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            node.name,
            node.endpoint,
            auth,
            if node.tags.is_empty() {
                "-".into()
            } else {
                node.tags.join(",")
            },
            if node.repositories.is_empty() {
                "-".into()
            } else {
                node.repositories.join(",")
            },
            if node.providers.is_empty() {
                "-".into()
            } else {
                node.providers.join(",")
            },
            node.max_concurrency
                .map_or_else(|| "-".into(), |max| max.to_string()),
            if node.enabled { "enabled" } else { "disabled" },
        );
    }
    if file.nodes.is_empty() {
        println!("(no static nodes)");
    }
    Ok(())
}

pub async fn run_nodes_command(paths: &Paths, command: NodesCommand) -> Result<()> {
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
                    "discovery: tailscale {}, online-only {}, port {}, cache {}s, probe cap {}ms",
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
                    file.discovery.cache_seconds,
                    file.discovery.probe_timeout_ms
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
        NodesCommand::Ls { json } => {
            let (file, exists) = load_nodes_config(paths)?;
            print_nodes_config_listing(&file, exists, json)?;
        }
        NodesCommand::Plan { requirements, json } => {
            crate::remote_shell::print_automatic_placement_plan(paths, &requirements, json).await?;
        }
    }
    Ok(())
}

fn configured_node_parts(
    node: &ConfiguredNode,
) -> Result<(RemoteHost, NodeAuthMethod, Option<String>)> {
    let auth = effective_auth(node)?;
    let mut token = None;
    let mut token_error = None;
    if auth == NodeAuthMethod::TokenEnv {
        let variable = node
            .token_env
            .as_deref()
            .ok_or_else(|| eyre!("nodes.toml node {} is missing token_env", node.name))?;
        match std::env::var(variable) {
            Ok(value) => token = Some(value),
            Err(_) => {
                token_error = Some(format!(
                    "environment variable {variable} required by nodes.toml node {} is not set",
                    node.name
                ));
            }
        }
    }
    let host = RemoteHost {
        name: node.name.clone(),
        endpoint: node.endpoint.clone(),
        tags: node.tags.clone(),
        repos: node.repositories.clone(),
        engine_endpoint: None,
        token,
        tailscale: auth == NodeAuthMethod::Tailscale,
    };
    Ok((host, auth, token_error))
}

fn configured_remote_host(node: &ConfiguredNode) -> Result<RemoteHost> {
    let (host, _, token_error) = configured_node_parts(node)?;
    if let Some(error) = token_error {
        bail!(error);
    }
    Ok(host)
}

pub fn resolve(paths: &Paths, name: &str) -> Result<RemoteHost> {
    let (nodes_file, _) = load_nodes_config(paths)?;
    if let Some(node) = nodes_file
        .nodes
        .iter()
        .find(|node| node.enabled && node.name.eq_ignore_ascii_case(name))
    {
        return configured_remote_host(node);
    }
    let hosts = load(paths)?;
    if let Some(host) = hosts.get(name).or_else(|| {
        hosts
            .values()
            .find(|host| host.name.eq_ignore_ascii_case(name))
    }) {
        return Ok(host.clone());
    }
    let discovery = &nodes_file.discovery;
    if discovery.tailscale
        && let Ok((peers, generated_at)) = read_tailscale_cache(paths)
        && tailscale_cache_is_fresh(
            generated_at,
            Duration::from_secs(u64::from(discovery.cache_seconds)),
        )
        && let Some((_, host)) = peers.iter().find_map(|peer| {
            let matches = tailscale_target_name(peer).eq_ignore_ascii_case(name)
                || peer.registry_name.eq_ignore_ascii_case(name)
                || peer.name.eq_ignore_ascii_case(name);
            matches
                .then(|| discovered_remote_host(peer, discovery.port))
                .flatten()
        })
    {
        return Ok(host);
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

pub(crate) fn remote_host_token(host: &RemoteHost) -> String {
    host.token
        .clone()
        .or_else(|| {
            if host.tailscale {
                None
            } else {
                std::env::var("HYPERLATTICE_MUX_TOKEN").ok()
            }
        })
        .unwrap_or_default()
}

pub(crate) async fn connect_remote_host(host: &RemoteHost, autostart: bool) -> Result<MuxClient> {
    if host.endpoint.starts_with("ssh://") {
        return if autostart {
            MuxClient::connect_ssh(&host.endpoint).await
        } else {
            MuxClient::connect_ssh_existing(&host.endpoint).await
        };
    }
    MuxClient::connect(&host.endpoint, &remote_host_token(host)).await
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeReport {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub endpoint: std::sync::Arc<str>,
    #[serde(default)]
    pub source: NodeSource,
    #[serde(default)]
    pub auth_method: NodeAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<DeclaredNodeCapabilities>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub speculative: bool,
    pub online: bool,
    pub node: Option<std::sync::Arc<NodeInfo>>,
    pub sessions: Option<usize>,
    pub panes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub probed_at: Option<chrono::DateTime<chrono::Utc>>,
}

// These placement decode mirrors must preserve the exact positional cache layout.
// CompactString fields are wire-compatible substitutions for String/Arc<str> fields.
#[doc(hidden)]
#[derive(Deserialize)]
pub struct NodePlacementDeclaredCapabilities {
    #[serde(default)]
    pub tags: Vec<CompactString>,
    #[serde(default)]
    pub os: Option<CompactString>,
    #[serde(default)]
    pub arch: Option<CompactString>,
    #[serde(default)]
    pub repositories: Vec<CompactString>,
    #[serde(default)]
    pub providers: Vec<CompactString>,
    #[serde(default)]
    pub max_concurrency: Option<usize>,
}

#[doc(hidden)]
#[derive(Deserialize)]
pub struct NodePlacementNodeId(pub CompactString);

#[doc(hidden)]
#[derive(Deserialize)]
pub struct NodePlacementNodeInfo {
    pub id: NodePlacementNodeId,
    pub name: CompactString,
    pub os: CompactString,
    pub arch: CompactString,
    #[serde(default)]
    pub tags: Vec<CompactString>,
}

#[doc(hidden)]
#[derive(Deserialize)]
pub struct NodePlacementCacheEntry {
    pub name: CompactString,
    #[serde(default)]
    pub aliases: Vec<CompactString>,
    pub endpoint: CompactString,
    #[serde(default)]
    pub source: NodeSource,
    #[serde(default)]
    pub auth_method: NodeAuthMethod,
    #[serde(default)]
    pub declared: Option<NodePlacementDeclaredCapabilities>,
    #[serde(default)]
    pub speculative: bool,
    pub online: bool,
    pub node: Option<NodePlacementNodeInfo>,
    pub sessions: Option<usize>,
    pub panes: Option<usize>,
    #[serde(default)]
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
    pub rtt_ms: Option<f64>,
    pub error: Option<CompactString>,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub probed_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Debug)]
struct NodeTarget {
    index: usize,
    name: String,
    aliases: Vec<String>,
    host: Option<RemoteHost>,
    autostart: bool,
    source: NodeSource,
    auth_method: NodeAuthMethod,
    declared: Option<DeclaredNodeCapabilities>,
    probe_timeout: Option<Duration>,
    pre_error: Option<String>,
    speculative: bool,
}

impl NodeTarget {
    fn endpoint_label(&self) -> String {
        self.host
            .as_ref()
            .map(|host| host.endpoint.clone())
            .unwrap_or_else(|| "local".into())
    }
}

const NODE_PROBE_POOL_CAPACITY: usize = 32;
const NODE_PROBE_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

struct PooledMuxConnection {
    client: Arc<MuxClient>,
    last_used: Instant,
}

fn node_probe_connection_pool()
-> &'static tokio::sync::Mutex<std::collections::HashMap<u64, PooledMuxConnection>> {
    static POOL: OnceLock<tokio::sync::Mutex<std::collections::HashMap<u64, PooledMuxConnection>>> =
        OnceLock::new();
    POOL.get_or_init(|| tokio::sync::Mutex::new(std::collections::HashMap::new()))
}

fn prune_node_probe_connection_pool(
    pool: &mut std::collections::HashMap<u64, PooledMuxConnection>,
    idle_timeout: Duration,
) {
    let now = Instant::now();
    pool.retain(|_, entry| {
        entry.client.is_connected() && now.saturating_duration_since(entry.last_used) < idle_timeout
    });
}

fn node_probe_connection_key(root: &std::path::Path, target: &NodeTarget) -> u64 {
    use std::hash::{Hash, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut hasher);
    target.autostart.hash(&mut hasher);
    if let Some(host) = target.host.as_ref() {
        host.endpoint.hash(&mut hasher);
        host.tailscale.hash(&mut hasher);
        host.token.hash(&mut hasher);
    }
    hasher.finish()
}

async fn connect_node_target(
    root: &std::path::Path,
    target: &NodeTarget,
) -> Result<(Arc<MuxClient>, u64), String> {
    connect_node_target_with_idle_timeout(root, target, NODE_PROBE_POOL_IDLE_TIMEOUT).await
}

async fn connect_node_target_with_idle_timeout(
    root: &std::path::Path,
    target: &NodeTarget,
    idle_timeout: Duration,
) -> Result<(Arc<MuxClient>, u64), String> {
    let key = node_probe_connection_key(root, target);
    {
        let mut pool = node_probe_connection_pool().lock().await;
        prune_node_probe_connection_pool(&mut pool, idle_timeout);
        if let Some(entry) = pool.get_mut(&key) {
            entry.last_used = Instant::now();
            return Ok((entry.client.clone(), key));
        }
    }

    let client = match target.host.as_ref() {
        Some(host) => connect_remote_host(host, target.autostart)
            .await
            .map_err(diagnostic_text)?,
        None => MuxClient::connect_root(root, target.autostart)
            .await
            .map_err(diagnostic_text)?,
    };
    let client = Arc::new(client);
    let mut pool = node_probe_connection_pool().lock().await;
    prune_node_probe_connection_pool(&mut pool, idle_timeout);
    if pool.len() >= NODE_PROBE_POOL_CAPACITY
        && !pool.contains_key(&key)
        && let Some(oldest) = pool
            .iter()
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(key, _)| *key)
    {
        pool.remove(&oldest);
    }
    pool.insert(
        key,
        PooledMuxConnection {
            client: client.clone(),
            last_used: Instant::now(),
        },
    );
    Ok((client, key))
}

async fn invalidate_node_probe_connection(key: u64, client: &Arc<MuxClient>) {
    let mut pool = node_probe_connection_pool().lock().await;
    if pool
        .get(&key)
        .is_some_and(|entry| Arc::ptr_eq(&entry.client, client))
    {
        pool.remove(&key);
    }
}

struct LightweightNodeStatus {
    node: Option<std::sync::Arc<NodeInfo>>,
    endpoint: std::sync::Arc<str>,
    sessions: usize,
    panes: usize,
    active_panes: Option<usize>,
    memory_bytes: Option<u64>,
}

impl From<ServerStatus> for LightweightNodeStatus {
    fn from(status: ServerStatus) -> Self {
        Self {
            node: status.node.map(std::sync::Arc::new),
            endpoint: status.endpoint.into(),
            sessions: status.sessions,
            panes: status.panes,
            active_panes: status.active_panes,
            memory_bytes: status.memory_bytes,
        }
    }
}

impl From<NodeStatus> for LightweightNodeStatus {
    fn from(status: NodeStatus) -> Self {
        Self {
            node: status.node,
            endpoint: status.endpoint,
            sessions: status.sessions,
            panes: status.panes,
            active_panes: status.active_panes,
            memory_bytes: status.memory_bytes,
        }
    }
}

async fn request_node_server_status(
    root: &std::path::Path,
    target: &NodeTarget,
) -> Result<(LightweightNodeStatus, f64), String> {
    let started = Instant::now();
    let (mut client, mut key) = connect_node_target(root, target).await?;
    for attempt in 0..2 {
        let request = if client.supports_capability(hl_mux::wire::CAPABILITY_NODE_STATUS) {
            Request::NodeStatus
        } else {
            Request::ServerStatus
        };
        match client.request(request).await {
            Ok(Response::NodeStatus(status)) => {
                return Ok((
                    LightweightNodeStatus::from(status),
                    started.elapsed().as_secs_f64() * 1000.0,
                ));
            }
            Ok(Response::ServerStatus(status)) => {
                return Ok((
                    LightweightNodeStatus::from(status),
                    started.elapsed().as_secs_f64() * 1000.0,
                ));
            }
            Ok(_) => return Err("unexpected mux response".into()),
            Err(_error) if attempt == 0 => {
                invalidate_node_probe_connection(key, &client).await;
                (client, key) = connect_node_target(root, target).await?;
            }
            Err(error) => return Err(diagnostic_text(error)),
        }
    }
    unreachable!()
}

struct NodeTargetPlan {
    targets: Vec<NodeTarget>,
    warnings: Vec<String>,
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
    if let Some(node) = report.node.as_ref() {
        return format!("{}/{}", node.os, node.arch);
    }
    if let Some(declared) = report.declared.as_ref()
        && (declared.os.is_some() || declared.arch.is_some())
    {
        return format!(
            "{}/{}",
            declared.os.as_deref().unwrap_or("-"),
            declared.arch.as_deref().unwrap_or("-")
        );
    }
    "-".into()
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

fn node_tags_text(report: &NodeReport) -> String {
    if let Some(node) = report.node.as_ref() {
        return if node.tags.is_empty() {
            "-".into()
        } else {
            node.tags.join(",")
        };
    }
    if let Some(declared) = report.declared.as_ref()
        && !declared.tags.is_empty()
    {
        return declared.tags.join(",");
    }
    "-".into()
}

fn offline_node_report(target: &NodeTarget, endpoint: String, error: String) -> NodeReport {
    NodeReport {
        name: target.name.clone(),
        aliases: target.aliases.clone(),
        endpoint: endpoint.into(),
        source: target.source,
        auth_method: target.auth_method,
        declared: target.declared.clone(),
        speculative: target.speculative,
        online: false,
        node: None,
        sessions: None,
        panes: None,
        active_panes: None,
        memory_bytes: None,
        rtt_ms: None,
        error: Some(error),
        cached: false,
        probed_at: Some(chrono::Utc::now()),
    }
}

fn merge_configured_tags(node: &mut NodeInfo, host: Option<&RemoteHost>) {
    let Some(host) = host else {
        return;
    };
    for tag in &host.tags {
        if !node
            .tags
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(tag))
        {
            node.tags.push(tag.clone());
        }
    }
}

async fn probe_node_report(
    root: std::path::PathBuf,
    target: NodeTarget,
    timeout_duration: Duration,
) -> NodeReport {
    let endpoint_label = target.endpoint_label();
    if let Some(error) = target.pre_error.clone() {
        return offline_node_report(&target, endpoint_label, error);
    }
    let timeout_duration = target
        .probe_timeout
        .map_or(timeout_duration, |probe_timeout| {
            probe_timeout.min(timeout_duration)
        });
    let probe = request_node_server_status(&root, &target);
    match tokio::time::timeout(timeout_duration, probe).await {
        Ok(Ok((status, rtt_ms))) => {
            let mut node = status.node;
            if let Some(node) = &mut node
                && target.host.as_ref().is_some_and(|host| {
                    host.tags.iter().any(|tag| {
                        !node
                            .tags
                            .iter()
                            .any(|existing| existing.eq_ignore_ascii_case(tag))
                    })
                })
            {
                merge_configured_tags(Arc::make_mut(node), target.host.as_ref());
            }
            NodeReport {
                name: target.name,
                aliases: target.aliases,
                endpoint: status.endpoint,
                source: target.source,
                auth_method: target.auth_method,
                declared: target.declared,
                speculative: target.speculative,
                online: true,
                node,
                sessions: Some(status.sessions),
                panes: Some(status.panes),
                active_panes: status.active_panes,
                memory_bytes: status.memory_bytes,
                rtt_ms: Some(rtt_ms),
                error: None,
                cached: false,
                probed_at: Some(chrono::Utc::now()),
            }
        }
        Ok(Err(error)) => offline_node_report(&target, endpoint_label, error),
        Err(_) => offline_node_report(
            &target,
            endpoint_label,
            format!("timed out after {:.1}s", timeout_duration.as_secs_f64()),
        ),
    }
}

pub(crate) async fn collect_nodes_probe(
    paths: &Paths,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
) -> Result<Vec<NodeReport>> {
    let jobs = jobs.clamp(1, 64);
    let plan = node_target_plan(paths, autostart, None).await?;
    for warning in &plan.warnings {
        eprintln!("warning: {warning}");
    }
    let root = paths.data.join("mux");
    let semaphore = Arc::new(tokio::sync::Semaphore::new(jobs));
    let mut tasks = tokio::task::JoinSet::new();
    for target in plan.targets {
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| eyre!("node probe scheduler closed"))?;
        let root = root.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let index = target.index;
            (index, probe_node_report(root, target, timeout).await)
        });
    }
    let mut reports = Vec::new();
    while let Some(result) = tasks.join_next().await {
        reports.push(result?);
    }
    reports.sort_by_key(|(index, _)| *index);
    let mut unique = Vec::<NodeReport>::new();
    let mut node_indices = std::collections::HashMap::<String, usize>::new();
    for (_, mut report) in reports {
        let node_key = report.node.as_ref().map(|node| node.id.as_str().to_owned());
        let duplicate = node_key
            .as_deref()
            .and_then(|key| node_indices.get(key).copied());
        if let Some(existing_index) = duplicate {
            let existing = &mut unique[existing_index];
            if !existing
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&report.name))
                && !existing.name.eq_ignore_ascii_case(&report.name)
            {
                existing.aliases.push(report.name);
            }
            for alias in report.aliases.drain(..) {
                if !existing
                    .aliases
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(&alias))
                    && !existing.name.eq_ignore_ascii_case(&alias)
                {
                    existing.aliases.push(alias);
                }
            }
        } else {
            if let Some(key) = node_key {
                node_indices.insert(key, unique.len());
            }
            unique.push(report);
        }
    }
    Ok(unique)
}

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn node_summary_text(reports: &[NodeReport], visible: usize, show_all: bool) -> String {
    let online = reports.iter().filter(|report| report.online).count();
    let total = reports.len();
    let mut summary = format!("nodes: {online}/{total} online");
    let sessions = reports
        .iter()
        .filter(|report| report.online)
        .filter_map(|report| report.sessions)
        .sum::<usize>();
    let panes = reports
        .iter()
        .filter(|report| report.online)
        .filter_map(|report| report.panes)
        .sum::<usize>();
    let active_panes = reports
        .iter()
        .filter(|report| report.online)
        .filter_map(|report| report.active_panes)
        .sum::<usize>();
    let pane_reports = reports
        .iter()
        .filter(|report| report.online && report.panes.is_some())
        .count();
    let active_reports = reports
        .iter()
        .filter(|report| report.online && report.panes.is_some() && report.active_panes.is_some())
        .count();
    let has_complete_active_panes = pane_reports > 0 && active_reports == pane_reports;
    if sessions > 0 || panes > 0 {
        let pane_summary = if has_complete_active_panes {
            format!("{active_panes}/{panes} panes active")
        } else {
            plural(panes, "pane", "panes")
        };
        summary.push_str(&format!(
            "; {}; {}",
            plural(sessions, "session", "sessions"),
            pane_summary
        ));
    }
    let memory_bytes = reports
        .iter()
        .filter(|report| report.online)
        .filter_map(|report| report.memory_bytes)
        .sum::<u64>();
    if memory_bytes > 0 {
        summary.push_str(&format!("; {}", memory_text(Some(memory_bytes))));
    }
    let hidden = reports.len().saturating_sub(visible);
    if hidden > 0 && !show_all {
        summary.push_str(&format!(
            "; {} hidden (use --all)",
            plural(hidden, "speculative candidate", "speculative candidates")
        ));
    }
    if reports.iter().any(|report| report.cached) {
        summary.push_str("; cached probe data");
    }
    summary
}

fn node_capacity_text(report: &NodeReport) -> String {
    let Some(max_concurrency) = report
        .declared
        .as_ref()
        .and_then(|declared| declared.max_concurrency)
    else {
        return "-".into();
    };
    match report.active_panes.or(report.panes) {
        Some(active) => format!("{active}/{max_concurrency}"),
        None => format!("-/{max_concurrency}"),
    }
}

fn node_table_lines(visible: &[&NodeReport]) -> Vec<String> {
    const HEADERS: [&str; 14] = [
        "NAME", "STATUS", "SOURCE", "AUTH", "NODE", "PLATFORM", "TAGS", "SESSIONS", "PANES",
        "CAPACITY", "MEMORY", "RTT", "AGE", "ENDPOINT",
    ];
    const OPTIONAL_DETAIL_COLUMNS: std::ops::Range<usize> = 4..12;

    let rows = visible
        .iter()
        .map(|report| {
            vec![
                if report.aliases.is_empty() {
                    report.name.clone()
                } else {
                    format!("{}(+{})", report.name, report.aliases.join(","))
                },
                if report.cached {
                    "cached".into()
                } else if report.online {
                    "online".into()
                } else {
                    "offline".into()
                },
                report.source.as_str().into(),
                report.auth_method.as_str().into(),
                node_text(report),
                platform_text(report),
                node_tags_text(report),
                report
                    .sessions
                    .map_or_else(|| "-".into(), |n| n.to_string()),
                match (report.active_panes, report.panes) {
                    (Some(active), Some(panes)) => format!("{active}/{panes}"),
                    (_, Some(panes)) => panes.to_string(),
                    _ => "-".into(),
                },
                node_capacity_text(report),
                memory_text(report.memory_bytes),
                report
                    .rtt_ms
                    .map_or_else(|| "-".into(), |rtt| format!("{rtt:.1}ms")),
                age_text(report.probed_at),
                report.endpoint.to_string(),
            ]
        })
        .collect::<Vec<_>>();

    let mut include = vec![true; HEADERS.len()];
    for column in OPTIONAL_DETAIL_COLUMNS {
        include[column] = rows.iter().any(|row| row[column] != "-");
    }
    let columns = include
        .iter()
        .enumerate()
        .filter_map(|(index, included)| included.then_some(index))
        .collect::<Vec<_>>();
    let widths = columns
        .iter()
        .map(|column| {
            rows.iter().fold(
                unicode_width::UnicodeWidthStr::width(HEADERS[*column]),
                |width, row| {
                    width.max(unicode_width::UnicodeWidthStr::width(row[*column].as_str()))
                },
            )
        })
        .collect::<Vec<_>>();

    let render_row = |values: &[String]| {
        let mut line = String::new();
        for (position, (column, width)) in columns.iter().zip(&widths).enumerate() {
            if position > 0 {
                line.push_str("  ");
            }
            let value = &values[*column];
            line.push_str(value);
            if position + 1 < columns.len() {
                let value_width = unicode_width::UnicodeWidthStr::width(value.as_str());
                line.push_str(&" ".repeat(width.saturating_sub(value_width)));
            }
        }
        line
    };

    let header_values = HEADERS
        .iter()
        .map(|header| (*header).to_owned())
        .collect::<Vec<_>>();
    let mut lines = vec![render_row(&header_values)];
    lines.extend(rows.iter().map(|row| render_row(row)));
    lines
}

pub fn node_reports_text(reports: &[NodeReport], json: bool, show_all: bool) -> Result<String> {
    if json {
        return Ok(format!("{}\n", serde_json::to_string_pretty(&reports)?));
    }
    let visible = reports
        .iter()
        .filter(|report| show_all || !report.speculative || report.online)
        .collect::<Vec<_>>();
    let mut output = String::new();
    output.push_str(&node_summary_text(reports, visible.len(), show_all));
    output.push('\n');
    for line in node_table_lines(&visible) {
        output.push_str(&line);
        output.push('\n');
    }
    for report in visible {
        if let Some(error) = &report.error {
            output.push_str(&format!("  error[{}]: {error}\n", report.name));
        }
    }
    Ok(output)
}

fn print_node_reports(reports: &[NodeReport], json: bool, show_all: bool) -> Result<()> {
    print!("{}", node_reports_text(reports, json, show_all)?);
    Ok(())
}

// Cache mirrors serialize every field positionally so bincode can decode them
// directly as the public report types; `skip_serializing_if` would corrupt that layout.
#[doc(hidden)]
#[derive(Serialize)]
pub struct CachedDeclaredNodeCapabilities<'a> {
    tags: &'a [String],
    os: &'a Option<String>,
    arch: &'a Option<String>,
    repositories: &'a [String],
    providers: &'a [String],
    max_concurrency: Option<usize>,
}

impl<'a> From<&'a DeclaredNodeCapabilities> for CachedDeclaredNodeCapabilities<'a> {
    fn from(value: &'a DeclaredNodeCapabilities) -> Self {
        Self {
            tags: &value.tags,
            os: &value.os,
            arch: &value.arch,
            repositories: &value.repositories,
            providers: &value.providers,
            max_concurrency: value.max_concurrency,
        }
    }
}

enum CachedNodeIdentity<'a> {
    Shared(&'a Arc<NodeInfo>),
    Direct(&'a NodeInfo),
}

// Delegating inside `Option` preserves the exact `Option<Arc<NodeInfo>>` wire layout;
// a derived enum representation would insert an extra variant tag.
impl Serialize for CachedNodeIdentity<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Shared(node) => node.serialize(serializer),
            Self::Direct(node) => node.serialize(serializer),
        }
    }
}

#[doc(hidden)]
#[derive(Serialize)]
pub struct CachedNodeReport<'a> {
    name: &'a str,
    aliases: &'a [String],
    endpoint: &'a str,
    source: NodeSource,
    auth_method: NodeAuthMethod,
    declared: Option<CachedDeclaredNodeCapabilities<'a>>,
    speculative: bool,
    online: bool,
    node: Option<CachedNodeIdentity<'a>>,
    sessions: Option<usize>,
    panes: Option<usize>,
    active_panes: Option<usize>,
    memory_bytes: Option<u64>,
    rtt_ms: Option<f64>,
    error: &'a Option<String>,
    cached: bool,
    probed_at: &'a Option<chrono::DateTime<chrono::Utc>>,
}

impl<'a> From<&'a NodeReport> for CachedNodeReport<'a> {
    fn from(value: &'a NodeReport) -> Self {
        Self {
            name: &value.name,
            aliases: &value.aliases,
            endpoint: value.endpoint.as_ref(),
            source: value.source,
            auth_method: value.auth_method,
            declared: value.declared.as_ref().map(Into::into),
            speculative: value.speculative,
            online: value.online,
            node: value.node.as_ref().map(CachedNodeIdentity::Shared),
            sessions: value.sessions,
            panes: value.panes,
            active_panes: value.active_panes,
            memory_bytes: value.memory_bytes,
            rtt_ms: value.rtt_ms,
            error: &value.error,
            cached: value.cached,
            probed_at: &value.probed_at,
        }
    }
}

impl<'a> From<&'a HostSessionsReport> for CachedNodeReport<'a> {
    fn from(value: &'a HostSessionsReport) -> Self {
        Self {
            name: &value.name,
            aliases: &value.aliases,
            endpoint: &value.endpoint,
            source: value.source,
            auth_method: value.auth_method,
            declared: value.declared.as_ref().map(Into::into),
            speculative: value.speculative,
            online: value.online,
            node: value.node.as_ref().map(CachedNodeIdentity::Direct),
            sessions: value.online.then_some(value.sessions.len()),
            panes: value.online.then(|| {
                value
                    .sessions
                    .iter()
                    .map(|session| session.panes)
                    .sum::<usize>()
            }),
            active_panes: value.active_panes,
            memory_bytes: value.memory_bytes,
            rtt_ms: value.rtt_ms,
            error: &value.error,
            cached: false,
            probed_at: &value.probed_at,
        }
    }
}

#[doc(hidden)]
#[derive(Serialize)]
pub struct CachedSessionInfo<'a> {
    id: &'a hl_mux::model::SessionId,
    label: &'a Option<String>,
    windows: usize,
    panes: usize,
    pane_ids: &'a [hl_mux::model::PaneId],
}

impl<'a> From<&'a SessionInfo> for CachedSessionInfo<'a> {
    fn from(value: &'a SessionInfo) -> Self {
        Self {
            id: &value.id,
            label: &value.label,
            windows: value.windows,
            panes: value.panes,
            pane_ids: &value.pane_ids,
        }
    }
}

struct CachedSessionList<'a>(&'a [SessionInfo]);

// Serialize the borrowed slice as a plain sequence so no per-report mirror vector is needed.
impl Serialize for CachedSessionList<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for session in self.0 {
            seq.serialize_element(&CachedSessionInfo::from(session))?;
        }
        seq.end()
    }
}

#[doc(hidden)]
#[derive(Serialize)]
pub struct CachedHostSessionsReport<'a> {
    name: &'a str,
    aliases: &'a [String],
    endpoint: &'a str,
    source: NodeSource,
    auth_method: NodeAuthMethod,
    declared: Option<CachedDeclaredNodeCapabilities<'a>>,
    speculative: bool,
    online: bool,
    node: &'a Option<NodeInfo>,
    active_panes: Option<usize>,
    memory_bytes: Option<u64>,
    sessions: CachedSessionList<'a>,
    session_revision: u64,
    rtt_ms: Option<f64>,
    error: &'a Option<String>,
    cached: bool,
    probed_at: &'a Option<chrono::DateTime<chrono::Utc>>,
}

impl<'a> From<&'a HostSessionsReport> for CachedHostSessionsReport<'a> {
    fn from(value: &'a HostSessionsReport) -> Self {
        Self {
            name: &value.name,
            aliases: &value.aliases,
            endpoint: &value.endpoint,
            source: value.source,
            auth_method: value.auth_method,
            declared: value.declared.as_ref().map(Into::into),
            speculative: value.speculative,
            online: value.online,
            node: &value.node,
            active_panes: value.active_panes,
            memory_bytes: value.memory_bytes,
            sessions: CachedSessionList(&value.sessions),
            session_revision: value.session_revision,
            rtt_ms: value.rtt_ms,
            error: &value.error,
            cached: value.cached,
            probed_at: &value.probed_at,
        }
    }
}

#[doc(hidden)]
pub enum CachedNodeReportSource<'a> {
    Nodes(&'a [NodeReport]),
    HostSessions(&'a [HostSessionsReport]),
}

impl Serialize for CachedNodeReportSource<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let len = match self {
            Self::Nodes(reports) => reports.len(),
            Self::HostSessions(reports) => reports.len(),
        };
        let mut seq = serializer.serialize_seq(Some(len))?;
        match self {
            Self::Nodes(reports) => {
                for report in *reports {
                    seq.serialize_element(&CachedNodeReport::from(report))?;
                }
            }
            Self::HostSessions(reports) => {
                for report in *reports {
                    seq.serialize_element(&CachedNodeReport::from(report))?;
                }
            }
        }
        seq.end()
    }
}

enum HostSessionCacheEntry<'a> {
    Current(&'a HostSessionsReport),
    Preserved(Box<HostSessionsReport>),
}

impl Serialize for HostSessionCacheEntry<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Current(report) => CachedHostSessionsReport::from(*report).serialize(serializer),
            Self::Preserved(report) => {
                CachedHostSessionsReport::from(report.as_ref()).serialize(serializer)
            }
        }
    }
}

#[doc(hidden)]
pub struct CachedHostSessionReportList<'a>(&'a [HostSessionsReport]);

impl<'a> From<&'a [HostSessionsReport]> for CachedHostSessionReportList<'a> {
    fn from(reports: &'a [HostSessionsReport]) -> Self {
        Self(reports)
    }
}

impl Serialize for CachedHostSessionReportList<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for report in self.0 {
            seq.serialize_element(&CachedHostSessionsReport::from(report))?;
        }
        seq.end()
    }
}

struct CachedMergedHostSessionReportList<'a>(&'a [HostSessionCacheEntry<'a>]);

impl Serialize for CachedMergedHostSessionReportList<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for entry in self.0 {
            seq.serialize_element(entry)?;
        }
        seq.end()
    }
}

const NODE_CACHE_MAGIC: &[u8; 5] = b"HLNC1";
const HOST_SESSION_CACHE_MAGIC: &[u8; 5] = b"HLSC1";

fn encode_compressed_cache<T: Serialize + ?Sized>(value: &T, magic: &[u8; 5]) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(magic.len());
    bytes.extend_from_slice(magic);
    {
        let mut encoder = lz4_flex::frame::FrameEncoder::new(&mut bytes);
        bincode::options()
            .with_varint_encoding()
            .serialize_into(&mut encoder, value)?;
        encoder.finish()?;
    }
    Ok(bytes)
}

fn decode_compressed_cache<T: DeserializeOwned>(bytes: &[u8], magic: &[u8; 5]) -> Result<T> {
    let Some(compressed) = bytes.strip_prefix(magic) else {
        return Ok(serde_json::from_slice(bytes)?);
    };
    Ok(bincode::options()
        .with_varint_encoding()
        .deserialize_from(lz4_flex::frame::FrameDecoder::new(compressed))?)
}

fn fold_legacy_json_cache<T: DeserializeOwned, A>(
    reader: impl std::io::Read,
    mut acc: A,
    mut fold: impl FnMut(&mut A, T),
) -> Result<A> {
    for item in serde_json::from_reader::<_, Vec<T>>(reader)? {
        fold(&mut acc, item);
    }
    Ok(acc)
}

fn fold_compressed_cache_reader<T: DeserializeOwned, A>(
    mut reader: impl std::io::Read,
    mut acc: A,
    mut fold: impl FnMut(&mut A, T),
) -> Result<A> {
    let len: u64 = bincode::options()
        .with_varint_encoding()
        .deserialize_from(&mut reader)?;
    for _ in 0..len {
        let item = bincode::options()
            .with_varint_encoding()
            .deserialize_from(&mut reader)?;
        fold(&mut acc, item);
    }
    Ok(acc)
}

fn fold_cache_file<T: DeserializeOwned, A>(
    mut file: std::fs::File,
    magic: &[u8; 5],
    acc: A,
    fold: impl FnMut(&mut A, T),
) -> Result<A> {
    let mut prefix = vec![0; magic.len()];
    match file.read_exact(&mut prefix) {
        Ok(()) if prefix == magic => {
            fold_compressed_cache_reader(lz4_flex::frame::FrameDecoder::new(file), acc, fold)
        }
        Ok(()) => {
            file.rewind()?;
            fold_legacy_json_cache(file, acc, fold)
        }
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            file.rewind()?;
            fold_legacy_json_cache(file, acc, fold)
        }
        Err(error) => Err(error.into()),
    }
}

fn write_owner_only_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp_name = path
        .file_name()
        .ok_or_else(|| eyre!("cache path has no file name"))?
        .to_os_string();
    tmp_name.push(".tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn remove_legacy_cache(path: &std::path::Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "warning: could not remove legacy cache {}: {}",
            path.display(),
            diagnostic_text(error)
        );
    }
}

fn node_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("node-cache.bin")
}

fn legacy_node_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("node-cache.json")
}

fn write_cached_node_cache<T: Serialize + ?Sized>(paths: &Paths, cached: &T) -> Result<()> {
    let bytes = encode_compressed_cache(cached, NODE_CACHE_MAGIC)?;
    write_owner_only_atomic(&node_cache_file(paths), &bytes)?;
    remove_legacy_cache(&legacy_node_cache_file(paths));
    Ok(())
}

pub(crate) fn write_node_cache(paths: &Paths, reports: &[NodeReport]) -> Result<()> {
    write_cached_node_cache(paths, &CachedNodeReportSource::Nodes(reports))
}

fn write_node_cache_from_host_sessions(
    paths: &Paths,
    reports: &[HostSessionsReport],
) -> Result<()> {
    write_cached_node_cache(paths, &CachedNodeReportSource::HostSessions(reports))
}

pub(crate) fn read_node_cache_bytes(paths: &Paths) -> Result<Vec<u8>> {
    match std::fs::read(node_cache_file(paths)) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::read(legacy_node_cache_file(paths))
                .map_err(|_| eyre!("no cached node reports; run `hyperlattice nodes` first"))
        }
        Err(error) => Err(error.into()),
    }
}

#[doc(hidden)]
pub fn fold_node_cache<T: DeserializeOwned, A>(
    paths: &Paths,
    acc: A,
    fold: impl FnMut(&mut A, T),
) -> Result<A> {
    match std::fs::File::open(node_cache_file(paths)) {
        Ok(file) => return fold_cache_file(file, NODE_CACHE_MAGIC, acc, fold),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let file = std::fs::File::open(legacy_node_cache_file(paths))
        .map_err(|_| eyre!("no cached node reports; run `hyperlattice nodes` first"))?;
    fold_legacy_json_cache(file, acc, fold)
}

pub(crate) fn read_node_cache(paths: &Paths) -> Result<Vec<NodeReport>> {
    let bytes = read_node_cache_bytes(paths)?;
    decode_compressed_cache::<Vec<NodeReport>>(&bytes, NODE_CACHE_MAGIC)
}

fn cached_nodes(paths: &Paths, json: bool, show_all: bool) -> Result<Vec<NodeReport>> {
    let mut reports = read_node_cache(paths)?;
    for report in &mut reports {
        report.cached = true;
    }
    print_node_reports(&reports, json, show_all)?;
    Ok(reports)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TailscalePeer {
    pub name: CompactString,
    pub registry_name: CompactString,
    pub dns_name: Option<CompactString>,
    pub os: Option<CompactString>,
    pub online: bool,
    pub ips: Vec<CompactString>,
    pub tags: Vec<CompactString>,
    pub suggested_endpoint: Option<CompactString>,
}

fn registry_name(raw: &str) -> CompactString {
    let mut output = CompactString::with_capacity(raw.len().min(64));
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

#[derive(Debug, Default)]
struct TailscaleStatusDocument<'a> {
    peers: Vec<TailscalePeerDocument<'a>>,
}

impl<'de> Deserialize<'de> for TailscaleStatusDocument<'de> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StatusVisitor;

        impl<'de> Visitor<'de> for StatusVisitor {
            type Value = TailscaleStatusDocument<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a Tailscale status object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut peers = Vec::new();
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key.as_ref() == "Peer" {
                        peers = map.next_value::<PeerEntries<'de>>()?.0;
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(TailscaleStatusDocument { peers })
            }
        }

        deserializer.deserialize_map(StatusVisitor)
    }
}

struct PeerEntries<'a>(Vec<TailscalePeerDocument<'a>>);

impl<'de> Deserialize<'de> for PeerEntries<'de> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct PeerEntriesVisitor;

        impl<'de> Visitor<'de> for PeerEntriesVisitor {
            type Value = PeerEntries<'de>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a Tailscale peer map")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while map.next_key::<IgnoredAny>()?.is_some() {
                    entries.push(map.next_value::<TailscalePeerDocument<'de>>()?);
                }
                Ok(PeerEntries(entries))
            }
        }

        deserializer.deserialize_map(PeerEntriesVisitor)
    }
}

#[derive(Debug)]
struct StringList(Vec<CompactString>);

impl<'de> Deserialize<'de> for StringList {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StringListVisitor;

        impl<'de> Visitor<'de> for StringListVisitor {
            type Value = StringList;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a string array")
            }

            fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut values = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(value) = seq.next_element::<CompactString>()? {
                    if !value.is_empty() {
                        values.push(value);
                    }
                }
                Ok(StringList(values))
            }
        }

        deserializer.deserialize_seq(StringListVisitor)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct TailscalePeerDocument<'a> {
    #[serde(rename = "HostName", borrow)]
    host_name: Option<Cow<'a, str>>,
    #[serde(rename = "DNSName", borrow)]
    dns_name: Option<Cow<'a, str>>,
    #[serde(rename = "OS", borrow)]
    os: Option<Cow<'a, str>>,
    #[serde(rename = "Online")]
    online: Option<bool>,
    #[serde(rename = "TailscaleIPs")]
    ips: Option<StringList>,
    #[serde(rename = "Tags")]
    tags: Option<StringList>,
}

fn compact_nonempty(value: Option<Cow<'_, str>>) -> Option<CompactString> {
    value
        .and_then(|value| (!value.as_ref().is_empty()).then(|| CompactString::from(value.as_ref())))
}

fn compact_dns_name(value: Option<Cow<'_, str>>) -> Option<CompactString> {
    value.and_then(|value| {
        let trimmed = value.as_ref().trim_end_matches('.');
        (!trimmed.is_empty()).then(|| CompactString::from(trimmed))
    })
}

pub fn parse_tailscale_status(bytes: &[u8]) -> Result<Vec<TailscalePeer>> {
    let status: TailscaleStatusDocument<'_> = sonic_rs::from_slice(bytes)?;
    let mut peers = Vec::with_capacity(status.peers.len());
    for peer in status.peers {
        let dns_name = compact_dns_name(peer.dns_name);
        let host_name = compact_nonempty(peer.host_name);
        let name = host_name.unwrap_or_else(|| {
            dns_name.as_deref().map_or_else(
                || CompactString::from("tailscale-peer"),
                CompactString::from,
            )
        });
        let ips: Vec<CompactString> = peer.ips.map(|ips| ips.0).unwrap_or_default();
        let suggested_endpoint = ips
            .iter()
            .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
            .or(ips.first())
            .map(|ip| {
                if ip.parse::<std::net::Ipv6Addr>().is_ok() {
                    compact_str::format_compact!("tcp://[{ip}]:7411")
                } else {
                    compact_str::format_compact!("tcp://{ip}:7411")
                }
            });
        peers.push(TailscalePeer {
            registry_name: registry_name(&name),
            name,
            dns_name,
            os: compact_nonempty(peer.os),
            online: peer.online.unwrap_or(false),
            ips,
            tags: peer.tags.map(|tags| tags.0).unwrap_or_default(),
            suggested_endpoint,
        });
    }
    peers.sort_by(|left, right| left.registry_name.cmp(&right.registry_name));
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

fn add_tailscale_peers(paths: &Paths, peers: &[TailscalePeer]) -> Result<(usize, usize, usize)> {
    let mut hosts = load(paths)?;
    let mut added = 0_usize;
    let mut already_registered = 0_usize;
    let mut skipped = 0_usize;
    for peer in peers {
        let Some(endpoint) = &peer.suggested_endpoint else {
            skipped += 1;
            continue;
        };
        if hosts.contains_key(peer.registry_name.as_str()) {
            already_registered += 1;
            continue;
        }
        hosts.insert(
            peer.registry_name.to_string(),
            RemoteHost {
                name: peer.registry_name.to_string(),
                endpoint: endpoint.to_string(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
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

const TAILSCALE_CACHE_MAGIC: &[u8; 5] = b"HLTS1";

fn tailscale_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("tailscale-discovery-cache.bin")
}

fn write_tailscale_cache(paths: &Paths, peers: &[TailscalePeer]) -> Result<()> {
    std::fs::create_dir_all(&paths.data)?;
    let tmp = paths.data.join("tailscale-discovery-cache.bin.tmp");
    let encoded = bincode::options().with_varint_encoding().serialize(peers)?;
    let compressed = lz4_flex::block::compress_prepend_size(&encoded);
    let mut bytes = Vec::with_capacity(TAILSCALE_CACHE_MAGIC.len() + compressed.len());
    bytes.extend_from_slice(TAILSCALE_CACHE_MAGIC);
    bytes.extend_from_slice(&compressed);
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, tailscale_cache_file(paths))?;
    Ok(())
}

fn read_tailscale_cache_bytes(bytes: &[u8]) -> Result<Vec<TailscalePeer>> {
    if let Some(compressed) = bytes.strip_prefix(TAILSCALE_CACHE_MAGIC) {
        let encoded = lz4_flex::block::decompress_size_prepended(compressed)?;
        return Ok(bincode::options()
            .with_varint_encoding()
            .deserialize(&encoded)?);
    }
    Ok(bincode::deserialize(bytes)?)
}

fn read_tailscale_cache(
    paths: &Paths,
) -> Result<(Vec<TailscalePeer>, Option<chrono::DateTime<chrono::Utc>>)> {
    let path = tailscale_cache_file(paths);
    let bytes = std::fs::read(&path).map_err(|_| {
        eyre!("no cached Tailscale discovery; run `hyperlattice hosts discover` first")
    })?;
    let generated_at = std::fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .map(chrono::DateTime::from);
    Ok((read_tailscale_cache_bytes(&bytes)?, generated_at))
}

fn cached_tailscale_peers(
    paths: &Paths,
    cache_max_age: Option<Duration>,
) -> Option<(Vec<TailscalePeer>, Option<chrono::DateTime<chrono::Utc>>)> {
    let max_age = cache_max_age?;
    let (peers, generated_at) = read_tailscale_cache(paths).ok()?;
    if !tailscale_cache_is_fresh(generated_at, max_age) {
        return None;
    }
    Some((peers, generated_at))
}

fn tailscale_cache_is_fresh(
    generated_at: Option<chrono::DateTime<chrono::Utc>>,
    max_age: Duration,
) -> bool {
    generated_at.is_some_and(|generated_at| {
        chrono::Utc::now() - generated_at
            <= chrono::Duration::from_std(max_age).unwrap_or(chrono::Duration::MAX)
    })
}

fn print_tailscale_cache_age(generated_at: Option<chrono::DateTime<chrono::Utc>>) {
    let age = age_text(generated_at);
    if age == "now" {
        eprintln!("using cached Tailscale discovery captured just now");
    } else {
        eprintln!("using cached Tailscale discovery captured {age} ago");
    }
}

fn tailscale_endpoint_for_port(peer: &TailscalePeer, port: u16) -> Option<String> {
    let ip = peer
        .ips
        .iter()
        .find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok())
        .or_else(|| peer.ips.first())?;
    if ip.parse::<std::net::Ipv6Addr>().is_ok() {
        Some(format!("tcp://[{ip}]:{port}"))
    } else {
        Some(format!("tcp://{ip}:{port}"))
    }
}

fn diagnostic_text(error: impl std::fmt::Display) -> String {
    error
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone)]
struct TailscaleDiscoveryMemoEntry {
    file_len: u64,
    file_modified: Option<std::time::SystemTime>,
    refreshed_at: Instant,
    peers: Option<Arc<Vec<TailscalePeer>>>,
    error: Option<String>,
}

fn tailscale_discovery_memo() -> &'static std::sync::Mutex<
    std::collections::HashMap<std::path::PathBuf, TailscaleDiscoveryMemoEntry>,
> {
    static MEMO: OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<std::path::PathBuf, TailscaleDiscoveryMemoEntry>,
        >,
    > = OnceLock::new();
    MEMO.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn tailscale_file_signature(path: &std::path::Path) -> (u64, Option<std::time::SystemTime>) {
    std::fs::metadata(path).map_or((0, None), |metadata| {
        (metadata.len(), metadata.modified().ok())
    })
}

fn memoized_tailscale_entry(
    path: &std::path::Path,
    cache_seconds: u32,
) -> Option<TailscaleDiscoveryMemoEntry> {
    let signature = tailscale_file_signature(path);
    tailscale_discovery_memo()
        .lock()
        .ok()?
        .get(path)
        .filter(|entry| {
            entry.file_len == signature.0
                && entry.file_modified == signature.1
                && entry.refreshed_at.elapsed() <= Duration::from_secs(u64::from(cache_seconds))
        })
        .cloned()
}

fn remember_tailscale_entry(
    path: &std::path::Path,
    peers: Option<Arc<Vec<TailscalePeer>>>,
    error: Option<String>,
) {
    let (file_len, file_modified) = tailscale_file_signature(path);
    if let Ok(mut memo) = tailscale_discovery_memo().lock() {
        memo.insert(
            path.to_path_buf(),
            TailscaleDiscoveryMemoEntry {
                file_len,
                file_modified,
                refreshed_at: Instant::now(),
                peers,
                error,
            },
        );
    }
}

fn tailscale_entry_result(
    entry: TailscaleDiscoveryMemoEntry,
) -> (Arc<Vec<TailscalePeer>>, Vec<String>) {
    let warnings = entry.error.into_iter().collect::<Vec<_>>();
    if let Some(peers) = entry.peers {
        return (peers, warnings);
    }
    let warning = if warnings.is_empty() {
        vec![
            "Tailscale discovery is unavailable; automatic node probing is limited to configured hosts"
                .into(),
        ]
    } else {
        warnings
    };
    (Arc::new(Vec::new()), warning)
}

async fn automatic_tailscale_peers(
    paths: &Paths,
    discovery: &DiscoveryConfig,
) -> (Arc<Vec<TailscalePeer>>, Vec<String>) {
    if !discovery.tailscale {
        return (Arc::new(Vec::new()), Vec::new());
    }
    let path = tailscale_cache_file(paths);
    let max_age = Duration::from_secs(u64::from(discovery.cache_seconds));
    if let Some(entry) = memoized_tailscale_entry(&path, discovery.cache_seconds) {
        return tailscale_entry_result(entry);
    }
    if let Ok((peers, generated_at)) = read_tailscale_cache(paths)
        && tailscale_cache_is_fresh(generated_at, max_age)
    {
        let peers = Arc::new(peers);
        remember_tailscale_entry(&path, Some(peers.clone()), None);
        return (peers, Vec::new());
    }

    static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _refresh_permit = REFRESH_LOCK.lock().await;
    if let Some(entry) = memoized_tailscale_entry(&path, discovery.cache_seconds) {
        return tailscale_entry_result(entry);
    }
    if let Ok((peers, generated_at)) = read_tailscale_cache(paths)
        && tailscale_cache_is_fresh(generated_at, max_age)
    {
        let peers = Arc::new(peers);
        remember_tailscale_entry(&path, Some(peers.clone()), None);
        return (peers, Vec::new());
    }

    let probe = tokio::task::spawn_blocking(|| -> Result<Vec<TailscalePeer>, String> {
        let output = run_tailscale_status().map_err(diagnostic_text)?;
        if !output.status.success() {
            let stderr = diagnostic_text(String::from_utf8_lossy(&output.stderr));
            return Err(if stderr.is_empty() {
                format!("tailscale status exited with {}", output.status)
            } else {
                stderr
            });
        }
        parse_tailscale_status(&output.stdout).map_err(diagnostic_text)
    })
    .await;

    match probe {
        Ok(Ok(peers)) => {
            let peers = Arc::new(peers);
            if let Err(error) = write_tailscale_cache(paths, &peers) {
                let warning = format!(
                    "Tailscale discovery succeeded but its cache could not be written: {}",
                    diagnostic_text(error)
                );
                remember_tailscale_entry(&path, Some(peers.clone()), Some(warning.clone()));
                return (peers, vec![warning]);
            }
            remember_tailscale_entry(&path, Some(peers.clone()), None);
            (peers, Vec::new())
        }
        result => {
            let error = match result {
                Ok(Err(error)) => error,
                Err(error) => diagnostic_text(error),
                Ok(Ok(_)) => unreachable!(),
            };
            let warning = format!(
                "Tailscale automatic discovery is unavailable ({error}); probing configured hosts only"
            );
            remember_tailscale_entry(&path, None, Some(warning.clone()));
            if let Ok((peers, _)) = read_tailscale_cache(paths) {
                let stale_warning =
                    format!("{warning}; using stale cached Tailscale discovery results");
                let peers = Arc::new(peers);
                remember_tailscale_entry(&path, Some(peers.clone()), Some(stale_warning.clone()));
                return (peers, vec![stale_warning]);
            }
            (Arc::new(Vec::new()), vec![warning])
        }
    }
}

fn run_tailscale_status() -> Result<std::process::Output> {
    let binary = tailscale_binary();
    std::process::Command::new(&binary)
        .args(["status", "--json"])
        .output()
        .map_err(|error| {
            eyre!(
                "could not run `{} status --json`: {error}. Install Tailscale or put tailscale in PATH",
                binary.display()
            )
        })
}

fn discover_tailscale(
    paths: &Paths,
    json: bool,
    online_only: bool,
    add: bool,
    cached: bool,
    cache_max_age: Option<Duration>,
) -> Result<()> {
    let cached_peers = if cached {
        Some(read_tailscale_cache(paths)?)
    } else {
        cached_tailscale_peers(paths, cache_max_age)
    };
    let mut peers = if let Some((peers, generated_at)) = cached_peers {
        print_tailscale_cache_age(generated_at);
        peers
    } else {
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
        let peers = parse_tailscale_status(&output.stdout)?;
        if let Err(error) = write_tailscale_cache(paths, &peers) {
            eprintln!("warning: could not write Tailscale discovery cache: {error}");
        }
        peers
    };
    if online_only {
        peers.retain(|peer| peer.online);
    }
    let (added, already_registered, skipped) = if add {
        add_tailscale_peers(paths, &peers)?
    } else {
        (0, 0, 0)
    };
    if json {
        let stdout = std::io::stdout();
        let mut output = std::io::BufWriter::new(stdout.lock());
        serde_json::to_writer_pretty(&mut output, &peers)?;
        writeln!(output)?;
        output.flush()?;
        if add {
            eprintln!(
                "registered {added} Tailscale peer(s); {already_registered} already registered, {skipped} skipped"
            );
        }
        return Ok(());
    }
    let stdout = std::io::stdout();
    let mut output = std::io::BufWriter::new(stdout.lock());
    writeln!(output, "NAME	STATUS	OS	TAILSCALE IPS	SUGGESTED ENDPOINT")?;
    for peer in &peers {
        write!(
            output,
            "{}	{}	{}	",
            peer.registry_name,
            if peer.online { "online" } else { "offline" },
            peer.os.as_deref().unwrap_or("-"),
        )?;
        if peer.ips.is_empty() {
            write!(output, "-")?;
        } else {
            for (index, ip) in peer.ips.iter().enumerate() {
                if index != 0 {
                    write!(output, ",")?;
                }
                write!(output, "{ip}")?;
            }
        }
        writeln!(
            output,
            "	{}",
            peer.suggested_endpoint.as_deref().unwrap_or("-"),
        )?;
    }
    output.flush()?;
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

fn node_matches_auto_constraints(node: &NodeInfo, requirements: &str) -> bool {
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
                "tag" => node.tags.iter().any(|tag| tag.eq_ignore_ascii_case(value)),
                "os" => node.os.eq_ignore_ascii_case(value),
                "arch" => node.arch.eq_ignore_ascii_case(value),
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
    let Ok(reports) = read_node_cache(paths) else {
        return local_auto_node(false);
    };
    let now = chrono::Utc::now();
    let mut seen_nodes = std::collections::HashSet::new();
    let best = reports
        .iter()
        .filter(|report| report.online)
        .filter(|report| {
            required_tag.is_none_or(|required| {
                report
                    .node
                    .as_ref()
                    .is_some_and(|node| node_matches_auto_constraints(node, required))
            })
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

fn registry_auth_method(host: &RemoteHost) -> NodeAuthMethod {
    if host.token.is_some() {
        NodeAuthMethod::Token
    } else if host.tailscale {
        NodeAuthMethod::Tailscale
    } else if host.endpoint.starts_with("ssh://") {
        NodeAuthMethod::Ssh
    } else {
        NodeAuthMethod::Unknown
    }
}

fn push_probe_target(
    targets: &mut Vec<NodeTarget>,
    endpoint_index: &mut std::collections::HashMap<String, usize>,
    target: NodeTarget,
) -> bool {
    if let Some(host) = target.host.as_ref() {
        let key = host.endpoint.to_ascii_lowercase();
        if let Some(existing) = endpoint_index.get(&key).copied() {
            if !targets[existing]
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&target.name))
                && !targets[existing].name.eq_ignore_ascii_case(&target.name)
            {
                targets[existing].aliases.push(target.name);
            }
            return false;
        }
        endpoint_index.insert(key, targets.len());
    }
    targets.push(target);
    true
}

fn tailscale_target_name(peer: &TailscalePeer) -> String {
    let candidate = peer
        .dns_name
        .as_deref()
        .filter(|name| valid_node_name(name))
        .or_else(|| {
            peer.name
                .split('.')
                .next()
                .filter(|name| valid_node_name(name))
        });
    candidate.unwrap_or(peer.registry_name.as_ref()).to_owned()
}

fn discovered_remote_host(peer: &TailscalePeer, port: u16) -> Option<(String, RemoteHost)> {
    let endpoint = tailscale_endpoint_for_port(peer, port)?;
    let name = tailscale_target_name(peer);
    let tags = peer
        .tags
        .iter()
        .map(|tag| tag.strip_prefix("tag:").unwrap_or(tag.as_ref()).to_owned())
        .collect();
    Some((
        name.clone(),
        RemoteHost {
            name,
            endpoint,
            tags,
            repos: Vec::new(),
            engine_endpoint: None,
            token: None,
            tailscale: true,
        },
    ))
}

async fn node_target_plan(
    paths: &Paths,
    autostart: bool,
    discovery_override: Option<bool>,
) -> Result<NodeTargetPlan> {
    let (nodes_file, _) = load_nodes_config(paths)?;
    let discovery = nodes_file.discovery.clone();
    let discovery_enabled = discovery_override.unwrap_or(discovery.tailscale);
    let mut warnings = Vec::new();
    let mut targets = vec![NodeTarget {
        index: 0,
        name: "local".into(),
        aliases: Vec::new(),
        host: None,
        autostart,
        source: NodeSource::Local,
        auth_method: NodeAuthMethod::Local,
        declared: None,
        probe_timeout: None,
        pre_error: None,
        speculative: false,
    }];
    let mut endpoint_index = std::collections::HashMap::new();
    let mut target_names = std::collections::HashSet::from(["local".to_owned()]);
    let mut static_names = std::collections::HashSet::new();
    let disabled = crate::machine::disabled_names(paths);
    let mut disabled_endpoints = std::collections::HashSet::new();

    for node in nodes_file.nodes.iter().filter(|node| node.enabled) {
        let (host, auth_method, pre_error) = configured_node_parts(node)?;
        let added = push_probe_target(
            &mut targets,
            &mut endpoint_index,
            NodeTarget {
                index: 0,
                name: node.name.clone(),
                aliases: Vec::new(),
                host: Some(host),
                autostart,
                source: NodeSource::Static,
                auth_method,
                declared: node.capabilities(),
                probe_timeout: None,
                pre_error,
                speculative: false,
            },
        );
        if added {
            static_names.insert(node.name.to_ascii_lowercase());
            target_names.insert(node.name.to_ascii_lowercase());
        }
    }

    for host in load(paths)?.into_values() {
        let host_name_key = host.name.to_ascii_lowercase();
        if static_names.contains(&host_name_key) {
            warnings.push(format!(
                "remote registry entry {} is shadowed by nodes.toml and was not probed separately",
                host.name
            ));
            continue;
        }
        if disabled.contains(&host.name) {
            target_names.insert(host_name_key);
            disabled_endpoints.insert(host.endpoint.to_ascii_lowercase());
            continue;
        }
        let auth_method = registry_auth_method(&host);
        let added = push_probe_target(
            &mut targets,
            &mut endpoint_index,
            NodeTarget {
                index: 0,
                name: host.name.clone(),
                aliases: Vec::new(),
                host: Some(host),
                autostart,
                source: NodeSource::Registry,
                auth_method,
                declared: None,
                probe_timeout: None,
                pre_error: None,
                speculative: false,
            },
        );
        if added {
            target_names.insert(host_name_key);
        }
    }

    if discovery_enabled {
        let (peers, discovery_warnings) = automatic_tailscale_peers(paths, &discovery).await;
        warnings.extend(discovery_warnings);
        for peer in peers.iter() {
            if discovery.online_only && !peer.online {
                continue;
            }
            let Some((name, host)) = discovered_remote_host(peer, discovery.port) else {
                continue;
            };
            let target_name_key = name.to_ascii_lowercase();
            if target_names.contains(&target_name_key)
                || disabled_endpoints.contains(&host.endpoint.to_ascii_lowercase())
            {
                continue;
            }
            let added = push_probe_target(
                &mut targets,
                &mut endpoint_index,
                NodeTarget {
                    index: 0,
                    name,
                    aliases: Vec::new(),
                    host: Some(host),
                    autostart: false,
                    source: NodeSource::Discovered,
                    auth_method: NodeAuthMethod::Tailscale,
                    declared: peer.os.as_ref().map(|os| DeclaredNodeCapabilities {
                        os: Some(os.to_string()),
                        ..DeclaredNodeCapabilities::default()
                    }),
                    probe_timeout: Some(Duration::from_millis(u64::from(
                        discovery.probe_timeout_ms,
                    ))),
                    pre_error: None,
                    speculative: true,
                },
            );
            if added {
                target_names.insert(target_name_key);
            }
        }
    }

    for (index, target) in targets.iter_mut().enumerate() {
        target.index = index;
    }
    Ok(NodeTargetPlan { targets, warnings })
}

#[derive(Clone, Debug)]
pub struct NodePlacementTarget {
    pub host: RemoteHost,
    pub aliases: Vec<String>,
    pub source: NodeSource,
    pub auth_method: NodeAuthMethod,
    pub declared: Option<DeclaredNodeCapabilities>,
    pub speculative: bool,
    pub pre_error: Option<String>,
}

pub async fn node_placement_targets(paths: &Paths) -> Result<Vec<NodePlacementTarget>> {
    let plan = node_target_plan(paths, false, None).await?;
    Ok(plan
        .targets
        .into_iter()
        .filter_map(|target| {
            target.host.map(|host| NodePlacementTarget {
                host,
                aliases: target.aliases,
                source: target.source,
                auth_method: target.auth_method,
                declared: target.declared,
                speculative: target.speculative,
                pre_error: target.pre_error,
            })
        })
        .collect())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostSessionsReport {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub endpoint: String,
    #[serde(default)]
    pub source: NodeSource,
    #[serde(default)]
    pub auth_method: NodeAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<DeclaredNodeCapabilities>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub speculative: bool,
    pub online: bool,
    pub node: Option<NodeInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_panes: Option<usize>,
    pub memory_bytes: Option<u64>,
    pub sessions: Vec<SessionInfo>,
    #[serde(default)]
    pub session_revision: u64,
    pub rtt_ms: Option<f64>,
    pub error: Option<String>,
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
        name: target.name.clone(),
        aliases: Vec::new(),
        endpoint,
        source: target.source,
        auth_method: target.auth_method,
        declared: target.declared.clone(),
        speculative: target.speculative,
        online: false,
        node: None,
        active_panes: None,
        memory_bytes: None,
        sessions: Vec::new(),
        session_revision: 0,
        rtt_ms: None,
        error: Some(error),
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
    let endpoint_label = target.endpoint_label();
    if let Some(error) = target.pre_error.clone() {
        return offline_sessions_report(&target, endpoint_label, error);
    }
    let timeout_duration = target
        .probe_timeout
        .map_or(timeout_duration, |probe_timeout| {
            probe_timeout.min(timeout_duration)
        });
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
    let endpoint_label = target.endpoint_label();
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
    let mut node = status.node;
    if let Some(node) = &mut node {
        merge_configured_tags(node, target.host.as_ref());
    }
    HostSessionsReport {
        name: target.name,
        aliases: target.aliases,
        endpoint: status.endpoint,
        source: target.source,
        auth_method: target.auth_method,
        declared: target.declared,
        speculative: target.speculative,
        online: true,
        node,
        active_panes: status.active_panes,
        memory_bytes: status.memory_bytes,
        sessions,
        session_revision,
        rtt_ms: Some(rtt_ms),
        error: None,
        cached: false,
        probed_at: Some(chrono::Utc::now()),
    }
}

fn print_host_sessions(reports: &[HostSessionsReport], json: bool, show_all: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(&reports)?);
        return Ok(());
    }
    println!("HOST\tNODE\tSESSION\tLABEL\tWINDOWS\tPANES\tATTACH");
    for report in reports
        .iter()
        .filter(|report| show_all || !report.speculative || report.online)
    {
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
    paths.data.join("host-session-cache.bin")
}

fn legacy_host_session_cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.data.join("host-session-cache.json")
}

fn write_host_session_cache(paths: &Paths, reports: &[HostSessionsReport]) -> Result<()> {
    let needs_previous = reports.iter().any(|report| !report.online);
    if !needs_previous {
        let bytes = encode_compressed_cache(
            &CachedHostSessionReportList::from(reports),
            HOST_SESSION_CACHE_MAGIC,
        )?;
        write_owner_only_atomic(&host_session_cache_file(paths), &bytes)?;
        remove_legacy_cache(&legacy_host_session_cache_file(paths));
        return Ok(());
    }
    let previous = read_host_session_cache(paths).unwrap_or_default();
    let mut previous_by_name = std::collections::HashMap::<&str, &HostSessionsReport>::new();
    for candidate in &previous {
        previous_by_name
            .entry(candidate.name.as_str())
            .or_insert(candidate);
        for alias in &candidate.aliases {
            previous_by_name.entry(alias.as_str()).or_insert(candidate);
        }
    }
    let mut merged = Vec::with_capacity(reports.len());
    let mut merged_names = std::collections::HashSet::new();
    for report in reports {
        if report.online {
            merged_names.insert(report.name.as_str());
            merged.push(HostSessionCacheEntry::Current(report));
            continue;
        }
        if let Some(preserved) = previous_by_name.get(report.name.as_str()).copied() {
            if merged_names.insert(preserved.name.as_str()) {
                let mut preserved = preserved.clone();
                preserved.online = false;
                preserved.error = report.error.clone();
                preserved.probed_at = report.probed_at;
                merged.push(HostSessionCacheEntry::Preserved(Box::new(preserved)));
            }
        } else {
            merged_names.insert(report.name.as_str());
            merged.push(HostSessionCacheEntry::Current(report));
        }
    }
    let bytes = encode_compressed_cache(
        &CachedMergedHostSessionReportList(&merged),
        HOST_SESSION_CACHE_MAGIC,
    )?;
    write_owner_only_atomic(&host_session_cache_file(paths), &bytes)?;
    remove_legacy_cache(&legacy_host_session_cache_file(paths));
    Ok(())
}

pub(crate) fn read_host_session_cache(paths: &Paths) -> Result<Vec<HostSessionsReport>> {
    match std::fs::read(host_session_cache_file(paths)) {
        Ok(bytes) => {
            decode_compressed_cache::<Vec<HostSessionsReport>>(&bytes, HOST_SESSION_CACHE_MAGIC)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let bytes = std::fs::read(legacy_host_session_cache_file(paths)).map_err(|_| {
                eyre!("no cached federated sessions; run `hyperlattice hosts sessions` first")
            })?;
            Ok(serde_json::from_slice(&bytes)?)
        }
        Err(error) => Err(error.into()),
    }
}

fn cached_host_sessions(
    paths: &Paths,
    json: bool,
    show_all: bool,
) -> Result<Vec<HostSessionsReport>> {
    let mut reports = read_host_session_cache(paths)?;
    for report in &mut reports {
        report.cached = true;
    }
    print_host_sessions(&reports, json, show_all)?;
    Ok(reports)
}

async fn probe_host_session_reports(
    paths: &Paths,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
) -> Result<Vec<HostSessionsReport>> {
    let jobs = jobs.clamp(1, 64);
    let plan = node_target_plan(paths, autostart, None).await?;
    for warning in &plan.warnings {
        eprintln!("warning: {warning}");
    }
    let targets = plan.targets;
    let mut prior_reports = Vec::new();
    let mut prior_indices = std::collections::HashMap::new();
    for report in read_host_session_cache(paths).unwrap_or_default() {
        let index = prior_reports.len();
        for alias in &report.aliases {
            prior_indices.insert(alias.clone(), index);
        }
        prior_indices.insert(report.name.clone(), index);
        prior_reports.push(Some(report));
    }
    let root = paths.data.join("mux");
    let semaphore = Arc::new(tokio::sync::Semaphore::new(jobs));
    let mut tasks = tokio::task::JoinSet::new();
    for target in targets {
        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| eyre!("node session probe scheduler closed"))?;
        let root = root.clone();
        let prior = prior_indices
            .get(&target.name)
            .and_then(|index| prior_reports.get_mut(*index)?.take());
        tasks.spawn(async move {
            let _permit = permit;
            let index = target.index;
            (
                index,
                probe_host_sessions(root, target, timeout, prior).await,
            )
        });
    }
    let mut reports = Vec::new();
    while let Some(result) = tasks.join_next().await {
        reports.push(result?);
    }
    reports.sort_by_key(|(index, _)| *index);
    let mut reports: Vec<HostSessionsReport> =
        reports.into_iter().map(|(_, report)| report).collect();
    let mut unique = Vec::<HostSessionsReport>::new();
    let mut node_indices = std::collections::HashMap::<String, usize>::new();
    for report in reports.drain(..) {
        let node_key = report.node.as_ref().map(|node| node.id.as_str().to_owned());
        let duplicate = node_key
            .as_deref()
            .and_then(|key| node_indices.get(key).copied());
        if let Some(existing_index) = duplicate {
            unique[existing_index].aliases.push(report.name);
        } else {
            if let Some(key) = node_key {
                node_indices.insert(key, unique.len());
            }
            unique.push(report);
        }
    }
    Ok(unique)
}

async fn host_sessions(
    paths: &Paths,
    json: bool,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
    show_all: bool,
) -> Result<Vec<HostSessionsReport>> {
    let reports = probe_host_session_reports(paths, timeout, jobs, autostart).await?;
    let _ = write_host_session_cache(paths, &reports);
    let _ = write_node_cache_from_host_sessions(paths, &reports);
    print_host_sessions(&reports, json, show_all)?;
    Ok(reports)
}

#[cfg(test)]
fn node_report_from_sessions(report: &HostSessionsReport) -> NodeReport {
    NodeReport {
        name: report.name.clone(),
        aliases: report.aliases.clone(),
        endpoint: report.endpoint.clone().into(),
        source: report.source,
        auth_method: report.auth_method,
        declared: report.declared.clone(),
        speculative: report.speculative,
        online: report.online,
        node: report.node.clone().map(std::sync::Arc::new),
        sessions: report.online.then_some(report.sessions.len()),
        panes: report.online.then(|| {
            report
                .sessions
                .iter()
                .map(|session| session.panes)
                .sum::<usize>()
        }),
        active_panes: report.active_panes,
        memory_bytes: report.memory_bytes,
        rtt_ms: report.rtt_ms,
        error: report.error.clone(),
        cached: false,
        probed_at: report.probed_at,
    }
}

pub(crate) async fn refresh_topology_caches(paths: &Paths) -> Result<()> {
    static REFRESH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REFRESH_LOCK.lock().await;
    let reports = probe_host_session_reports(paths, Duration::from_secs(1), 16, false).await?;
    write_host_session_cache(paths, &reports)?;
    write_node_cache_from_host_sessions(paths, &reports)
}

pub fn print_nodes(reports: &[NodeReport], json: bool, show_all: bool) -> Result<()> {
    print_node_reports(reports, json, show_all)
}

pub async fn refresh_nodes_cache(
    paths: &Paths,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
) -> Result<Vec<NodeReport>> {
    let reports = collect_nodes_probe(paths, timeout, jobs, autostart).await?;
    let _ = write_node_cache(paths, &reports);
    Ok(reports)
}

pub async fn nodes(
    paths: &Paths,
    json: bool,
    timeout: Duration,
    jobs: usize,
    autostart: bool,
    cached: bool,
    show_all: bool,
) -> Result<Vec<NodeReport>> {
    if cached {
        return cached_nodes(paths, json, show_all);
    }
    let reports = refresh_nodes_cache(paths, timeout, jobs, autostart).await?;
    print_node_reports(&reports, json, show_all)?;
    Ok(reports)
}

pub fn add_host(paths: &Paths, name: String, endpoint: String, tailscale: bool) -> Result<()> {
    if !valid_name(&name) {
        bail!("host names may use ASCII letters, digits, '.', '_' and '-' only");
    }
    validate_host_endpoint(&endpoint)?;
    if endpoint.starts_with("tcp://") && !tailscale {
        bail!("tcp hosts need --token, HYPERLATTICE_MUX_TOKEN, or --tailscale");
    }
    let mut hosts = load(paths)?;
    if hosts.contains_key(&name) {
        bail!("remote host already exists: {name}");
    }
    hosts.insert(
        name.clone(),
        RemoteHost {
            name,
            endpoint,
            tags: Vec::new(),
            repos: Vec::new(),
            engine_endpoint: None,
            token: None,
            tailscale,
        },
    );
    save(paths, &hosts)?;
    Ok(())
}

pub fn remove_host(paths: &Paths, name: &str) -> Result<()> {
    let mut hosts = load(paths)?;
    if hosts.remove(name).is_none() {
        bail!("unknown remote host: {name}");
    }
    save(paths, &hosts)?;
    crate::machine::forget(paths, name);
    Ok(())
}

pub async fn run(paths: &Paths, command: HostsCommand) -> Result<()> {
    match command {
        HostsCommand::Add {
            name,
            endpoint,
            tags,
            repos,
            engine_endpoint,
            token,
            tailscale,
        } => {
            if !valid_name(&name) {
                bail!("host names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            validate_host_endpoint(&endpoint)?;
            for capability in tags.iter().chain(&repos) {
                if capability.is_empty()
                    || capability.len() > 64
                    || !capability.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
                {
                    bail!(
                        "host tags and repos may use ASCII letters, digits, '.', '_' and '-' only"
                    );
                }
            }
            if let Some(engine_endpoint) = &engine_endpoint {
                hl_mux::client::validate_ssh_endpoint(engine_endpoint)?;
            }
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
                    tags,
                    repos,
                    engine_endpoint,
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
                            "tags": host.tags,
                            "repos": host.repos,
                            "engine_endpoint": host.engine_endpoint,
                            "token_configured": host.token.is_some(),
                            "tailscale_auth": host.tailscale,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&public)?);
            } else {
                println!("NAME\tENDPOINT\tAUTH\tTAGS\tREPOS");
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
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        host.name,
                        host.endpoint,
                        auth,
                        host.tags.join(","),
                        host.repos.join(",")
                    );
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
            let memory = status
                .memory_bytes
                .map(|bytes| format!(", {} MiB", bytes / (1024 * 1024)))
                .unwrap_or_default();
            println!(
                "{name}: online ({}/{}, {} sessions, {}/{} panes active{}, hyperlattice-mux {}, tags={}, repos={})",
                status.os,
                status.arch,
                status.sessions,
                status.active_panes.unwrap_or(status.panes),
                status.panes,
                memory,
                status.version,
                if host.tags.is_empty() {
                    "-".into()
                } else {
                    host.tags.join(",")
                },
                if host.repos.is_empty() {
                    "-".into()
                } else {
                    host.repos.join(",")
                },
            );
        }
        HostsCommand::Remove { name } => {
            let mut hosts = load(paths)?;
            if hosts.remove(&name).is_none() {
                bail!("remote host not found: {name}");
            }
            save(paths, &hosts)?;
            crate::machine::forget(paths, &name);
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
            all,
        } => {
            if watch {
                if json || cached {
                    bail!("--watch requires live table output");
                }
                let timeout = parse_nodes_timeout(&timeout)?;
                loop {
                    print!("\x1b[2J\x1b[H");
                    host_sessions(paths, false, timeout, jobs, !no_autostart, all).await?;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
            if cached {
                cached_host_sessions(paths, json, all)?;
            } else {
                let timeout = parse_nodes_timeout(&timeout)?;
                host_sessions(paths, json, timeout, jobs, !no_autostart, all).await?;
            }
        }
        HostsCommand::Discover {
            json,
            online,
            add,
            cached,
            cache_max_age,
        } => {
            let cache_max_age = cache_max_age
                .as_deref()
                .map(parse_nodes_timeout)
                .transpose()?;
            discover_tailscale(paths, json, online, add, cached, cache_max_age)?;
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
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
                token: None,
                tailscale: false,
            },
        );
        hosts.insert(
            "tailscale-builder".to_owned(),
            RemoteHost {
                name: "tailscale-builder".into(),
                endpoint: "tcp://100.64.0.2:7411".into(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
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

    #[test]
    fn configured_tags_merge_into_live_node_identity_once() {
        let mut node = NodeInfo::new("builder");
        node.tags.push("linux".into());
        let host = RemoteHost {
            name: "builder".into(),
            endpoint: "tcp://builder:7411".into(),
            tags: vec!["linux".into(), "gpu".into()],
            repos: Vec::new(),
            engine_endpoint: None,
            token: None,
            tailscale: false,
        };
        merge_configured_tags(&mut node, Some(&host));
        assert_eq!(node.tags, ["linux", "gpu"]);
    }

    #[tokio::test]
    async fn static_nodes_use_full_timeout_while_discovered_peers_use_probe_cap() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"version = 1

[discovery]
tailscale = true
online_only = true
port = 7412
cache_seconds = 60
probe_timeout_ms = 123

[[nodes]]
name = "static-slow-link"
endpoint = "tcp://100.64.0.10:7412"
auth = "tailscale"
"#,
        )
        .unwrap();
        let peers = vec![TailscalePeer {
            name: "mesh-peer".into(),
            registry_name: "mesh-peer".into(),
            dns_name: None,
            os: None,
            online: true,
            ips: vec!["100.64.0.20".into()],
            tags: vec!["tag:gpu".into()],
            suggested_endpoint: Some("tcp://100.64.0.20:7411".into()),
        }];
        write_tailscale_cache(&paths, &peers).unwrap();

        let plan = node_target_plan(&paths, false, None).await.unwrap();
        let static_target = plan
            .targets
            .iter()
            .find(|target| target.name == "static-slow-link")
            .unwrap();
        assert_eq!(static_target.probe_timeout, None);
        let discovered = plan
            .targets
            .iter()
            .find(|target| target.name == "mesh-peer")
            .unwrap();
        assert_eq!(discovered.probe_timeout, Some(Duration::from_millis(123)));
        assert_eq!(discovered.host.as_ref().unwrap().tags, ["gpu"]);
    }

    #[tokio::test]
    async fn discovered_duplicate_names_are_planned_once() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r#"version = 1

[discovery]
tailscale = true
online_only = true
port = 7411
cache_seconds = 60
"#,
        )
        .unwrap();
        let peer = |ip: &str| TailscalePeer {
            name: "mesh-peer".into(),
            registry_name: "mesh-peer".into(),
            dns_name: None,
            os: None,
            online: true,
            ips: vec![ip.into()],
            tags: Vec::new(),
            suggested_endpoint: Some(format!("tcp://{ip}:7411").into()),
        };
        write_tailscale_cache(&paths, &[peer("100.64.0.20"), peer("100.64.0.21")]).unwrap();

        let plan = node_target_plan(&paths, false, None).await.unwrap();
        assert_eq!(
            plan.targets
                .iter()
                .filter(|target| target.name == "mesh-peer")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn automatic_tailscale_peers_reuses_cached_peer_allocation() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let peers = vec![TailscalePeer {
            name: "mesh-peer".into(),
            registry_name: "mesh-peer".into(),
            dns_name: None,
            os: None,
            online: true,
            ips: vec!["100.64.0.20".into()],
            tags: Vec::new(),
            suggested_endpoint: Some("tcp://100.64.0.20:7411".into()),
        }];
        write_tailscale_cache(&paths, &peers).unwrap();
        let discovery = DiscoveryConfig {
            tailscale: true,
            cache_seconds: 60,
            ..DiscoveryConfig::default()
        };

        let (first, first_warnings) = automatic_tailscale_peers(&paths, &discovery).await;
        let (second, second_warnings) = automatic_tailscale_peers(&paths, &discovery).await;
        assert!(first_warnings.is_empty());
        assert!(second_warnings.is_empty());
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn placement_targets_include_declared_static_capabilities() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r##"
version = 1

[discovery]
tailscale = false

[[nodes]]
name = "builder"
endpoint = "ssh://builder@example.com/127.0.0.1:7411"
auth = "ssh"
tags = ["gpu"]
repositories = ["hyperlattice/hyperlattice"]
providers = ["codex"]
max_concurrency = 3
"##,
        )
        .unwrap();

        let targets = node_placement_targets(&paths).await.unwrap();
        let target = targets
            .iter()
            .find(|target| target.host.name == "builder")
            .expect("static placement target");
        assert_eq!(target.source, NodeSource::Static);
        assert_eq!(
            target.declared.as_ref().unwrap().repositories[0],
            "hyperlattice/hyperlattice"
        );
        assert_eq!(target.declared.as_ref().unwrap().providers[0], "codex");
        assert_eq!(target.declared.as_ref().unwrap().max_concurrency, Some(3));
    }

    #[test]
    fn resolve_uses_fresh_discovered_cache_names() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::write(
            nodes_config_file(&paths),
            r##"
version = 1

[discovery]
tailscale = true
port = 7412
cache_seconds = 30
"##,
        )
        .unwrap();
        write_tailscale_cache(
            &paths,
            &[TailscalePeer {
                name: "gpu-box.tailnet.ts.net".into(),
                registry_name: "gpu-box".into(),
                dns_name: Some("gpu-box.tailnet.ts.net".into()),
                os: Some("linux".into()),
                online: true,
                ips: vec!["100.64.0.20".into()],
                tags: vec!["tag:gpu".into()],
                suggested_endpoint: None,
            }],
        )
        .unwrap();

        let host = resolve(&paths, "gpu-box").unwrap();
        assert_eq!(host.endpoint, "tcp://100.64.0.20:7412");
        assert_eq!(host.tags, vec!["gpu"]);
        assert!(host.tailscale);
    }

    #[tokio::test]
    async fn registry_entry_named_local_is_not_shadowed_by_builtin_local() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        let mut hosts = BTreeMap::new();
        hosts.insert(
            "local".to_owned(),
            RemoteHost {
                name: "local".into(),
                endpoint: "ssh://localhost/127.0.0.1:7411".into(),
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
                token: None,
                tailscale: false,
            },
        );
        save(&paths, &hosts).unwrap();

        let plan = node_target_plan(&paths, false, Some(false)).await.unwrap();
        assert!(
            plan.targets
                .iter()
                .any(|target| { target.name == "local" && target.source == NodeSource::Registry }),
            "registry entry named local was not included in probe targets"
        );
        assert!(
            !plan
                .warnings
                .iter()
                .any(|warning| warning.contains("shadowed by nodes.toml")),
            "builtin local incorrectly produced a nodes.toml shadow warning"
        );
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
                tags: vec!["linux".into()],
                repos: vec!["hyperlattice".into()],
                engine_endpoint: None,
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
                    tags: Vec::new(),
                    repos: Vec::new(),
                    engine_endpoint: None,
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
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded["builder"].tags, ["linux"]);
        assert_eq!(loaded["builder"].repos, ["hyperlattice"]);
        assert!(
            run(
                &paths,
                HostsCommand::Add {
                    name: "tailnet".into(),
                    endpoint: "tcp://100.64.0.2:7411".into(),
                    tags: Vec::new(),
                    repos: Vec::new(),
                    engine_endpoint: None,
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
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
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
                tags: Vec::new(),
                repos: Vec::new(),
                engine_endpoint: None,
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
            peers[1].suggested_endpoint.as_deref(),
            Some("tcp://100.64.0.2:7411")
        );
        assert_eq!(peers[1].tags, vec!["tag:server"]);
    }

    #[test]
    fn tailscale_status_handles_escapes_nulls_and_nested_unknowns() {
        let sample = br#"{
            "Version": "1.0",
            "Unknown": {"nested": ["value", {"deep": true}], "escaped": "quote: \""},
            "Peer": {
                "nodekey:one": {
                    "HostName": "work\u002dbox",
                    "DNSName": null,
                    "OS": "",
                    "Online": true,
                    "TailscaleIPs": ["fd7a:115c:a1e0::2"],
                    "Tags": null,
                    "CapMap": {"https": [], "nested": {"value": [1, 2, 3]}}
                }
            }
        }"#;
        let peers = parse_tailscale_status(sample).unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, "work-box");
        assert_eq!(peers[0].registry_name, "work-box");
        assert_eq!(peers[0].dns_name, None);
        assert_eq!(peers[0].os, None);
        assert_eq!(peers[0].ips, vec!["fd7a:115c:a1e0::2"]);
        assert_eq!(
            peers[0].suggested_endpoint.as_deref(),
            Some("tcp://[fd7a:115c:a1e0::2]:7411")
        );
        assert!(peers[0].tags.is_empty());
    }

    fn large_tailscale_status_fixture(peers: usize) -> String {
        let mut sample = String::from(r#"{"Peer":{"#);
        for index in (0..peers).rev() {
            if index != peers - 1 {
                sample.push(',');
            }
            sample.push_str(&format!(
                r#""nodekey:{index}":{{"HostName":"peer-{index:06}","DNSName":"peer-{index:06}.tailnet.ts.net.","OS":"linux","Online":true,"TailscaleIPs":["100.64.{}.{}"],"Tags":["tag:hyperlattice"],"Notes":"nested {{ [ \"quotes\" ] }} {padding}","CapMap":{{"nested":[{{"braces":"{{}}","list":[1,2,3]}}]}}}}"#,
                index % 200,
                index % 250,
                padding = "x".repeat(512),
            ));
        }
        sample.push_str("}}");
        sample
    }

    #[test]
    fn tailscale_status_large_input_preserves_peers_and_errors() {
        let sample = large_tailscale_status_fixture(2_400);
        assert!(sample.len() >= 1_500_000);
        let peers = parse_tailscale_status(sample.as_bytes()).unwrap();
        assert_eq!(peers.len(), 2_400);
        assert_eq!(peers[0].registry_name, "peer-000000");
        assert_eq!(peers[2_399].registry_name, "peer-002399");
        assert_eq!(
            peers[0].suggested_endpoint.as_deref(),
            Some("tcp://100.64.0.0:7411")
        );

        let malformed = sample.replacen(r#""Online":true"#, r#""Online":trux"#, 1);
        assert!(parse_tailscale_status(malformed.as_bytes()).is_err());
    }

    #[test]
    fn tailscale_status_rejects_malformed_input() {
        for sample in [
            br#"{"Peer": {"nodekey:one": {"HostName": "broken""#.as_slice(),
            br#"{"Peer": {}} trailing"#.as_slice(),
            br#"{"Peer": {"nodekey:one": {"HostName": "bad\q"}}}"#.as_slice(),
        ] {
            assert!(parse_tailscale_status(sample).is_err());
        }
        assert!(
            parse_tailscale_status(br#"{"Peer": {}}"#)
                .unwrap()
                .is_empty()
        );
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
                suggested_endpoint: Some("tcp://100.64.0.2:7411".into()),
            },
            TailscalePeer {
                name: "endpointless".into(),
                registry_name: "endpointless".into(),
                dns_name: None,
                os: None,
                online: true,
                ips: Vec::new(),
                tags: Vec::new(),
                suggested_endpoint: None,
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

    #[test]
    fn tailscale_discovery_cache_round_trips_owner_only_file() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let peers = vec![TailscalePeer {
            name: "Workbox 2".into(),
            registry_name: "workbox-2".into(),
            dns_name: Some("workbox-2.tailnet.ts.net".into()),
            os: Some("macos".into()),
            online: true,
            ips: vec!["100.64.0.2".into()],
            tags: vec!["tag:server".into()],
            suggested_endpoint: Some("tcp://100.64.0.2:7411".into()),
        }];
        write_tailscale_cache(&paths, &peers).unwrap();
        let (cached, generated_at) = read_tailscale_cache(&paths).unwrap();
        assert_eq!(cached, peers);
        assert!(generated_at.is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(tailscale_cache_file(&paths))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn tailscale_discovery_cache_reads_legacy_uncompressed_entries() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let peers = vec![TailscalePeer {
            name: "legacy".into(),
            registry_name: "legacy".into(),
            dns_name: None,
            os: None,
            online: true,
            ips: vec!["100.64.0.9".into()],
            tags: Vec::new(),
            suggested_endpoint: Some("tcp://100.64.0.9:7411".into()),
        }];
        std::fs::create_dir_all(&paths.data).unwrap();
        std::fs::write(
            tailscale_cache_file(&paths),
            bincode::serialize(&peers).unwrap(),
        )
        .unwrap();
        let (cached, generated_at) = read_tailscale_cache(&paths).unwrap();
        assert_eq!(cached, peers);
        assert!(generated_at.is_some());
    }

    #[test]
    fn tailscale_cache_max_age_is_opt_in() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        write_tailscale_cache(&paths, &[]).unwrap();
        assert!(cached_tailscale_peers(&paths, None).is_none());
        assert!(cached_tailscale_peers(&paths, Some(Duration::from_secs(60))).is_some());
    }

    #[test]
    fn tailscale_cache_freshness_uses_capture_age() {
        let now = chrono::Utc::now();
        assert!(tailscale_cache_is_fresh(Some(now), Duration::from_secs(60)));
        assert!(!tailscale_cache_is_fresh(
            Some(now - chrono::Duration::minutes(2)),
            Duration::from_secs(60)
        ));
        assert!(!tailscale_cache_is_fresh(None, Duration::from_secs(60)));
    }

    #[test]
    fn tailscale_registry_names_are_valid_and_bounded() {
        assert_eq!(registry_name("Workbox 2"), "workbox-2");
        assert_eq!(registry_name("---"), "tailscale-peer");
        assert!(valid_name(&registry_name("a very/long host name")));
        assert!(registry_name(&"x".repeat(200)).len() <= 64);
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
            endpoint: format!("tcp://{name}:7411").into(),
            source: NodeSource::Registry,
            auth_method: NodeAuthMethod::Token,
            declared: None,
            speculative: false,
            online: true,
            node: Some(std::sync::Arc::new(hl_mux::model::NodeInfo {
                id: hl_mux::model::NodeId::new(),
                name: name.into(),
                os: "macos".into(),
                arch: "arm64".into(),
                tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            })),
            sessions: Some(1),
            panes: Some(panes),
            active_panes: None,
            memory_bytes: Some(memory_bytes),
            rtt_ms: Some(1.0),
            error: None,
            cached: false,
            probed_at: Some(chrono::Utc::now() - chrono::Duration::seconds(age_seconds)),
        }
    }

    #[test]
    fn offline_node_display_falls_back_to_declared_capabilities() {
        let mut report = cached_report("declared-node", 0, 1, 0);
        report.node = None;
        report.online = false;
        report.declared = Some(DeclaredNodeCapabilities {
            tags: vec!["gpu".into(), "linux".into()],
            os: Some("linux".into()),
            arch: Some("x86_64".into()),
            repositories: Vec::new(),
            providers: Vec::new(),
            max_concurrency: None,
        });
        assert_eq!(node_tags_text(&report), "gpu,linux");
        assert_eq!(platform_text(&report), "linux/x86_64");
    }

    #[test]
    fn node_table_omits_empty_detail_columns_for_offline_nodes() {
        let mut report = cached_report("local", 0, 0, 0);
        report.online = false;
        report.node = None;
        report.sessions = None;
        report.panes = None;
        report.memory_bytes = None;
        report.rtt_ms = None;

        let lines = node_table_lines(&[&report]);
        assert_eq!(
            lines[0].split_whitespace().collect::<Vec<_>>(),
            ["NAME", "STATUS", "SOURCE", "AUTH", "AGE", "ENDPOINT"]
        );
        assert_eq!(
            lines[1].split_whitespace().collect::<Vec<_>>(),
            [
                "local",
                "offline",
                "registry",
                "token",
                "now",
                "tcp://local:7411"
            ]
        );
        assert!(!lines[0].contains("SESSIONS"));
    }

    #[test]
    fn node_summary_includes_online_cluster_capacity() {
        let mut first = cached_report("builder", 2, 1024 * 1024, 0);
        first.sessions = Some(1);
        let mut second = cached_report("runner", 3, 1024 * 1024, 0);
        second.sessions = Some(2);
        let reports = vec![first, second];

        assert_eq!(
            node_summary_text(&reports, 2, true),
            "nodes: 2/2 online; 3 sessions; 5 panes; 2.0MiB"
        );
    }

    #[test]
    fn node_summary_and_table_prefer_active_pane_capacity() {
        let mut report = cached_report("builder", 4, 1024 * 1024, 0);
        report.sessions = Some(2);
        report.active_panes = Some(1);
        let reports = vec![report];

        assert_eq!(
            node_summary_text(&reports, 1, true),
            "nodes: 1/1 online; 2 sessions; 1/4 panes active; 1.0MiB"
        );
        let lines = node_table_lines(&[&reports[0]]);
        assert!(lines[1].split_whitespace().any(|cell| cell == "1/4"));
    }

    #[test]
    fn node_table_shows_declared_automatic_capacity() {
        let mut report = cached_report("builder", 4, 1024 * 1024, 0);
        report.active_panes = Some(2);
        report.declared = Some(DeclaredNodeCapabilities {
            tags: Vec::new(),
            os: None,
            arch: None,
            repositories: Vec::new(),
            providers: Vec::new(),
            max_concurrency: Some(8),
        });

        let lines = node_table_lines(&[&report]);
        assert!(lines[0].contains("CAPACITY"));
        assert!(lines[1].split_whitespace().any(|cell| cell == "2/8"));
    }

    #[test]
    fn node_table_hides_capacity_without_declared_limits() {
        let report = cached_report("builder", 4, 1024 * 1024, 0);
        let lines = node_table_lines(&[&report]);
        assert!(!lines[0].contains("CAPACITY"));
    }

    #[test]
    fn node_summary_counts_hidden_speculative_candidates() {
        let mut visible_report = cached_report("builder", 2, 1024, 0);
        visible_report.sessions = None;
        visible_report.panes = None;
        visible_report.memory_bytes = None;
        let mut hidden_report = cached_report("mesh-peer", 0, 0, 0);
        hidden_report.speculative = true;
        hidden_report.online = false;
        let reports = vec![visible_report, hidden_report];

        assert_eq!(
            node_summary_text(&reports, 1, false),
            "nodes: 1/2 online; 1 speculative candidate hidden (use --all)"
        );
        assert_eq!(node_summary_text(&reports, 2, true), "nodes: 1/2 online");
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
            source: NodeSource::Registry,
            auth_method: NodeAuthMethod::Ssh,
            declared: None,
            speculative: false,
            online,
            node: online.then(|| NodeInfo::new("builder")),
            active_panes: online.then_some(1),
            memory_bytes: None,
            sessions: Vec::new(),
            session_revision: 0,
            rtt_ms: online.then_some(1.0),
            error: (!online).then(|| "offline".into()),
            cached: false,
            probed_at: Some(chrono::Utc::now()),
        };
        write_host_session_cache(&paths, &[report(true)]).unwrap();
        write_host_session_cache(&paths, &[report(false)]).unwrap();
        let bytes = std::fs::read(host_session_cache_file(&paths)).unwrap();
        assert!(bytes.starts_with(HOST_SESSION_CACHE_MAGIC));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(host_session_cache_file(&paths))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let cached = read_host_session_cache(&paths).unwrap();
        assert_eq!(cached.len(), 1);
        assert!(!cached[0].online);
        assert_eq!(cached[0].error.as_deref(), Some("offline"));
        assert!(cached[0].node.is_some());
        assert_eq!(cached[0].active_panes, Some(1));
        assert_eq!(node_report_from_sessions(&cached[0]).active_panes, Some(1));
    }

    #[test]
    fn host_session_node_cache_matches_materialized_node_reports() {
        let report = HostSessionsReport {
            name: "builder".into(),
            aliases: vec!["builder-alias".into()],
            endpoint: "ssh://builder".into(),
            source: NodeSource::Registry,
            auth_method: NodeAuthMethod::Ssh,
            declared: None,
            speculative: false,
            online: true,
            node: Some(NodeInfo::new("builder")),
            active_panes: Some(1),
            memory_bytes: Some(1024),
            sessions: Vec::new(),
            session_revision: 3,
            rtt_ms: Some(2.5),
            error: None,
            cached: false,
            probed_at: Some(chrono::Utc::now()),
        };
        let materialized = node_report_from_sessions(&report);
        let materialized_cache = vec![CachedNodeReport::from(&materialized)];
        let direct_cache = vec![CachedNodeReport::from(&report)];

        let expected = encode_compressed_cache(&materialized_cache, NODE_CACHE_MAGIC).unwrap();
        let direct = encode_compressed_cache(&direct_cache, NODE_CACHE_MAGIC).unwrap();
        assert_eq!(direct, expected);
        let decoded =
            decode_compressed_cache::<Vec<NodeReport>>(&direct, NODE_CACHE_MAGIC).unwrap();
        assert_eq!(decoded[0].name, "builder");
        assert_eq!(decoded[0].endpoint.as_ref(), "ssh://builder");
        assert_eq!(decoded[0].active_panes, Some(1));
        assert!(decoded[0].node.is_some());
    }

    #[test]
    fn placement_cache_entries_stream_compressed_and_legacy_json_caches() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let report = cached_report_with_tags("builder", 3, 20_000_000, 5, &["gpu"]);
        write_node_cache(&paths, std::slice::from_ref(&report)).unwrap();

        let compressed: Vec<NodePlacementCacheEntry> =
            fold_node_cache(&paths, Vec::new(), |entries, entry| entries.push(entry)).unwrap();
        assert_eq!(compressed.len(), 1);
        assert_eq!(compressed[0].name, "builder");
        assert_eq!(
            compressed[0].node.as_ref().map(|node| node.os.as_str()),
            Some("macos")
        );
        assert_eq!(compressed[0].active_panes.or(compressed[0].panes), Some(3));

        std::fs::remove_file(node_cache_file(&paths)).unwrap();
        std::fs::write(
            legacy_node_cache_file(&paths),
            serde_json::to_vec(&[report]).unwrap(),
        )
        .unwrap();
        let legacy: Vec<NodePlacementCacheEntry> =
            fold_node_cache(&paths, Vec::new(), |entries, entry| entries.push(entry)).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].name, "builder");
        assert_eq!(legacy[0].panes, Some(3));
    }

    #[test]
    fn node_cache_round_trips_compressed_owner_only_file() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let mut report = cached_report("builder", 3, 20_000_000, 5);
        report.active_panes = Some(2);
        write_node_cache(&paths, &[report]).unwrap();

        let bytes = std::fs::read(node_cache_file(&paths)).unwrap();
        assert!(bytes.starts_with(NODE_CACHE_MAGIC));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(node_cache_file(&paths))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let cached = read_node_cache(&paths).unwrap();
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].name, "builder");
        assert_eq!(cached[0].panes, Some(3));
        assert_eq!(cached[0].active_panes, Some(2));
        assert_eq!(cached[0].endpoint.as_ref(), "tcp://builder:7411");
    }

    #[test]
    fn node_cache_reads_legacy_json_and_replaces_it() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let report = cached_report("legacy-builder", 2, 10_000_000, 5);
        std::fs::write(
            legacy_node_cache_file(&paths),
            serde_json::to_vec(&[report]).unwrap(),
        )
        .unwrap();

        let cached = read_node_cache(&paths).unwrap();
        assert_eq!(cached[0].name, "legacy-builder");
        write_node_cache(&paths, &cached).unwrap();
        assert!(!legacy_node_cache_file(&paths).exists());
        assert!(node_cache_file(&paths).exists());
    }

    #[test]
    fn host_session_cache_reads_legacy_json_and_replaces_it() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let report = HostSessionsReport {
            name: "legacy-builder".into(),
            aliases: Vec::new(),
            endpoint: "ssh://legacy-builder".into(),
            source: NodeSource::Registry,
            auth_method: NodeAuthMethod::Ssh,
            declared: None,
            speculative: false,
            online: true,
            node: Some(NodeInfo::new("legacy-builder")),
            active_panes: None,
            memory_bytes: None,
            sessions: Vec::new(),
            session_revision: 7,
            rtt_ms: Some(1.0),
            error: None,
            cached: false,
            probed_at: Some(chrono::Utc::now()),
        };
        std::fs::write(
            legacy_host_session_cache_file(&paths),
            serde_json::to_vec(&[report]).unwrap(),
        )
        .unwrap();

        let cached = read_host_session_cache(&paths).unwrap();
        assert_eq!(cached[0].name, "legacy-builder");
        assert_eq!(cached[0].session_revision, 7);
        write_host_session_cache(&paths, &cached).unwrap();
        assert!(!legacy_host_session_cache_file(&paths).exists());
        assert!(host_session_cache_file(&paths).exists());
    }

    #[tokio::test]
    async fn node_probe_pool_expires_idle_connections() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("mux");
        std::fs::create_dir_all(&root).unwrap();
        tokio::spawn(hl_mux::server::run_server(root.clone(), 4096));
        loop {
            if MuxClient::connect_root(&root, false).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let target = NodeTarget {
            index: 0,
            name: "pool-test".into(),
            aliases: Vec::new(),
            host: None,
            autostart: false,
            source: NodeSource::Local,
            auth_method: NodeAuthMethod::Local,
            declared: None,
            probe_timeout: None,
            pre_error: None,
            speculative: false,
        };

        let idle_timeout = Duration::from_millis(100);
        let (first, key) = connect_node_target_with_idle_timeout(&root, &target, idle_timeout)
            .await
            .unwrap();
        let (reused, _) = connect_node_target_with_idle_timeout(&root, &target, idle_timeout)
            .await
            .unwrap();
        assert!(Arc::ptr_eq(&first, &reused));

        tokio::time::sleep(idle_timeout + Duration::from_millis(50)).await;
        let (replacement, _) = connect_node_target_with_idle_timeout(&root, &target, idle_timeout)
            .await
            .unwrap();
        assert!(!Arc::ptr_eq(&first, &replacement));

        let _ = replacement.request(Request::ServerStop).await;
        let mut pool = node_probe_connection_pool().lock().await;
        pool.remove(&key);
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
                    source: NodeSource::Registry,
                    auth_method: NodeAuthMethod::Token,
                    declared: None,
                    speculative: false,
                    online: true,
                    node: Some(std::sync::Arc::new(NodeInfo {
                        id: hl_mux::model::NodeId::new(),
                        name: "gpu-only".into(),
                        os: "linux".into(),
                        arch: "x86_64".into(),
                        tags: vec!["gpu".into(), "linux".into()],
                    })),
                    sessions: Some(0),
                    panes: Some(0),
                    active_panes: Some(0),
                    memory_bytes: Some(1),
                    rtt_ms: Some(1.0),
                    error: None,
                    cached: false,
                    probed_at: Some(now),
                },
                NodeReport {
                    name: "gpu-heavy".into(),
                    aliases: Vec::new(),
                    endpoint: "tcp://gpu-heavy:7411".into(),
                    source: NodeSource::Registry,
                    auth_method: NodeAuthMethod::Token,
                    declared: None,
                    speculative: false,
                    online: true,
                    node: Some(std::sync::Arc::new(NodeInfo {
                        id: hl_mux::model::NodeId::new(),
                        name: "gpu-heavy".into(),
                        os: "linux".into(),
                        arch: "x86_64".into(),
                        tags: vec!["gpu".into(), "heavy".into(), "linux".into()],
                    })),
                    sessions: Some(0),
                    panes: Some(1),
                    active_panes: Some(1),
                    memory_bytes: Some(1),
                    rtt_ms: Some(1.0),
                    error: None,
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
        std::sync::Arc::make_mut(alias.node.as_mut().unwrap()).id =
            local.node.as_ref().unwrap().id.clone();
        let reports = vec![local, alias];
        std::fs::write(
            paths.data.join("node-cache.json"),
            serde_json::to_vec(&reports).unwrap(),
        )
        .unwrap();
        assert_eq!(select_auto_node(&paths, None).host, None);
    }
}

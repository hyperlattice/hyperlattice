use core::net::IpAddr;
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const NODES_FILE_NAME: &str = "nodes.toml";
pub const DEFAULT_TAILSCALE_PORT: u16 = 7411;
pub const DEFAULT_DISCOVERY_CACHE_SECONDS: u32 = 15;
pub const DEFAULT_DISCOVERY_PROBE_TIMEOUT_MS: u32 = 1_000;

fn default_true() -> bool {
    true
}

fn default_discovery_port() -> u16 {
    DEFAULT_TAILSCALE_PORT
}

fn default_discovery_cache_seconds() -> u32 {
    DEFAULT_DISCOVERY_CACHE_SECONDS
}

fn default_discovery_probe_timeout_ms() -> u32 {
    DEFAULT_DISCOVERY_PROBE_TIMEOUT_MS
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfiguredAuth {
    #[default]
    Auto,
    Tailscale,
    TokenEnv,
    Ssh,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodeAuthMethod {
    #[default]
    Unknown,
    Local,
    Ssh,
    Token,
    TokenEnv,
    Tailscale,
}

impl NodeAuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Local => "local",
            Self::Ssh => "ssh",
            Self::Token => "token",
            Self::TokenEnv => "token-env",
            Self::Tailscale => "tailscale",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodeSource {
    #[default]
    Unknown,
    Registry,
    Local,
    Static,
    Discovered,
}

impl NodeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Registry => "registry",
            Self::Local => "local",
            Self::Static => "static",
            Self::Discovered => "discovered",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredNodeCapabilities {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrency: Option<usize>,
}

impl DeclaredNodeCapabilities {
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
            && self.os.is_none()
            && self.arch.is_none()
            && self.repositories.is_empty()
            && self.providers.is_empty()
            && self.max_concurrency.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfiguredNode {
    pub name: String,
    pub endpoint: String,
    #[serde(default)]
    pub auth: ConfiguredAuth,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub os: Option<String>,
    #[serde(default)]
    pub arch: Option<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub max_concurrency: Option<usize>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl ConfiguredNode {
    pub fn capabilities(&self) -> Option<DeclaredNodeCapabilities> {
        let capabilities = DeclaredNodeCapabilities {
            tags: self.tags.clone(),
            os: self.os.clone(),
            arch: self.arch.clone(),
            repositories: self.repositories.clone(),
            providers: self.providers.clone(),
            max_concurrency: self.max_concurrency,
        };
        (!capabilities.is_empty()).then_some(capabilities)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscoveryConfig {
    #[serde(default)]
    pub tailscale: bool,
    #[serde(default = "default_true")]
    pub online_only: bool,
    #[serde(default = "default_discovery_port")]
    pub port: u16,
    #[serde(default = "default_discovery_cache_seconds")]
    pub cache_seconds: u32,
    #[serde(default = "default_discovery_probe_timeout_ms")]
    pub probe_timeout_ms: u32,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            tailscale: false,
            online_only: true,
            port: DEFAULT_TAILSCALE_PORT,
            cache_seconds: DEFAULT_DISCOVERY_CACHE_SECONDS,
            probe_timeout_ms: DEFAULT_DISCOVERY_PROBE_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodesFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub discovery: DiscoveryConfig,
    #[serde(default)]
    pub nodes: Vec<ConfiguredNode>,
}

pub fn valid_node_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn clean_list(values: &[String], field: &str, node: &str) -> Result<Vec<String>> {
    let mut cleaned = Vec::with_capacity(values.len());
    let mut seen = BTreeSet::new();
    for value in values {
        let value = value.trim();
        if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
            bail!("nodes.toml node {node} has an invalid {field} entry");
        }
        if seen.insert(value.to_ascii_lowercase()) {
            cleaned.push(value.to_owned());
        }
    }
    Ok(cleaned)
}

fn valid_env_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        && !value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_digit())
}

pub fn endpoint_is_probably_tailscale(endpoint: &str) -> bool {
    let Some(address) = endpoint.strip_prefix("tcp://") else {
        return false;
    };
    let host = address
        .rsplit_once(':')
        .map(|(host, _)| host.trim_matches(['[', ']']))
        .unwrap_or(address);
    host.parse::<IpAddr>().is_ok_and(|ip| match ip {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]),
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            segments[0] == 0xfd7a && segments[1] == 0x115c && segments[2] == 0xa1e0
        }
    })
}

pub fn validate_endpoint(endpoint: &str) -> Result<()> {
    if endpoint.starts_with("ssh://") {
        return hl_mux::client::validate_ssh_endpoint(endpoint);
    }
    let Some(address) = endpoint.strip_prefix("tcp://") else {
        bail!("node endpoints must use ssh:// or tcp://");
    };
    let valid = !address.is_empty()
        && !address.contains('/')
        && !address.bytes().any(|byte| byte.is_ascii_whitespace())
        && address.rsplit_once(':').is_some_and(|(host, port)| {
            let valid_host = if host.contains(':') {
                host.strip_prefix('[')
                    .and_then(|host| host.strip_suffix(']'))
                    .is_some_and(|host| host.parse::<core::net::Ipv6Addr>().is_ok())
            } else {
                !host.contains(['[', ']'])
            };
            valid_host
                && !host.is_empty()
                && !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port != 0)
        });
    if !valid {
        bail!("invalid tcp mux endpoint; use tcp://host:port");
    }
    Ok(())
}

pub fn effective_auth(node: &ConfiguredNode) -> Result<NodeAuthMethod> {
    let ssh = node.endpoint.starts_with("ssh://");
    match node.auth {
        ConfiguredAuth::Ssh if ssh => Ok(NodeAuthMethod::Ssh),
        ConfiguredAuth::Ssh => bail!(
            "nodes.toml node {} uses ssh auth with a non-ssh endpoint",
            node.name
        ),
        ConfiguredAuth::Tailscale if !ssh => Ok(NodeAuthMethod::Tailscale),
        ConfiguredAuth::Tailscale => bail!(
            "nodes.toml node {} uses tailscale auth with an ssh endpoint",
            node.name
        ),
        ConfiguredAuth::TokenEnv if !ssh => {
            if node.token_env.is_some() {
                Ok(NodeAuthMethod::TokenEnv)
            } else {
                bail!(
                    "nodes.toml node {} uses token-env auth without token_env",
                    node.name
                )
            }
        }
        ConfiguredAuth::TokenEnv => bail!(
            "nodes.toml node {} uses token-env auth with an ssh endpoint",
            node.name
        ),
        ConfiguredAuth::Auto if ssh => Ok(NodeAuthMethod::Ssh),
        ConfiguredAuth::Auto if node.token_env.is_some() => Ok(NodeAuthMethod::TokenEnv),
        ConfiguredAuth::Auto if endpoint_is_probably_tailscale(&node.endpoint) => {
            Ok(NodeAuthMethod::Tailscale)
        }
        ConfiguredAuth::Auto => bail!(
            "nodes.toml node {} needs auth = \"tailscale\" or token_env for its tcp endpoint",
            node.name
        ),
    }
}

pub fn validate_nodes_file(file: &NodesFile) -> Result<()> {
    if file.version > 1 {
        bail!(
            "nodes.toml version {} is newer than this Hyperlattice understands (maximum 1)",
            file.version
        );
    }
    if file.discovery.port == 0 {
        bail!("nodes.toml discovery.port cannot be zero");
    }
    if file.discovery.cache_seconds > 3600 {
        bail!("nodes.toml discovery.cache_seconds must be at most 3600");
    }
    if !(100..=10_000).contains(&file.discovery.probe_timeout_ms) {
        bail!("nodes.toml discovery.probe_timeout_ms must be between 100 and 10000");
    }
    let mut names = BTreeSet::new();
    let mut endpoints = BTreeSet::new();
    for node in &file.nodes {
        if !valid_node_name(&node.name) {
            bail!(
                "nodes.toml node name {:?} is invalid; use 1-64 ASCII letters, digits, '.', '_' or '-'",
                node.name
            );
        }
        if node.name.eq_ignore_ascii_case("local") || node.name.eq_ignore_ascii_case("auto") {
            bail!(
                "nodes.toml node name {} is reserved for local or automatic placement",
                node.name
            );
        }
        if !names.insert(node.name.to_ascii_lowercase()) {
            bail!("nodes.toml contains duplicate node name {}", node.name);
        }
        validate_endpoint(&node.endpoint)?;
        if !endpoints.insert(node.endpoint.to_ascii_lowercase()) {
            bail!("nodes.toml contains duplicate endpoint {}", node.endpoint);
        }
        if let Some(token_env) = &node.token_env
            && !valid_env_name(token_env)
        {
            bail!(
                "nodes.toml node {} has invalid token_env {:?}; use uppercase environment variable syntax",
                node.name,
                token_env
            );
        }
        if node.token_env.is_some()
            && !matches!(node.auth, ConfiguredAuth::Auto | ConfiguredAuth::TokenEnv)
        {
            bail!(
                "nodes.toml node {} sets token_env but does not use token-env auth",
                node.name
            );
        }
        effective_auth(node)?;
        clean_list(&node.tags, "tag", &node.name)?;
        clean_list(&node.repositories, "repository", &node.name)?;
        clean_list(&node.providers, "provider", &node.name)?;
        if let Some(max) = node.max_concurrency
            && !(1..=1024).contains(&max)
        {
            bail!(
                "nodes.toml node {} max_concurrency must be between 1 and 1024",
                node.name
            );
        }
        for (field, value) in [("os", &node.os), ("arch", &node.arch)] {
            if let Some(value) = value
                && (value.trim().is_empty()
                    || value.len() > 64
                    || value.chars().any(char::is_control))
            {
                bail!("nodes.toml node {} has an invalid {field} value", node.name);
            }
        }
    }
    Ok(())
}

pub fn parse_nodes_file(text: &str) -> Result<NodesFile> {
    let mut file: NodesFile =
        toml::from_str(text).map_err(|error| eyre!("invalid nodes.toml: {error}"))?;
    validate_nodes_file(&file)?;
    for node in &mut file.nodes {
        node.tags = clean_list(&node.tags, "tag", &node.name)?;
        node.repositories = clean_list(&node.repositories, "repository", &node.name)?;
        node.providers = clean_list(&node.providers, "provider", &node.name)?;
        if let Some(os) = &mut node.os {
            *os = os.trim().to_owned();
        }
        if let Some(arch) = &mut node.arch {
            *arch = arch.trim().to_owned();
        }
    }
    Ok(file)
}

pub const NODES_FILE_TEMPLATE: &str = r#"# Hyperlattice federated node configuration.
# Tokens are never stored here. Use token_env or Tailscale whois authentication.
version = 1

[discovery]
# Probe unregistered Tailscale peers as tokenless mux candidates.
tailscale = true
# Skip peers Tailscale already knows are offline.
online_only = true
# Hyperlattice mux daemon port on Tailscale peers.
port = 7411
# Reuse tailscale status results for this many seconds.
cache_seconds = 15
# Cap speculative probes of unregistered peers; use a static node for slow links.
probe_timeout_ms = 1000

# Declarative static nodes are probed before entries in hosts.json and before
# discovered Tailscale peers. Uncomment and edit this example:
# [[nodes]]
# name = "buildbox"
# endpoint = "tcp://100.64.0.2:7411"
# auth = "tailscale"
# tags = ["linux", "gpu", "heavy"]
# os = "linux"
# arch = "x86_64"
# repositories = ["hyperlattice"]
# providers = ["codex"]
# max_concurrency = 8
#
# For token-authenticated private TCP endpoints, use an environment variable:
# [[nodes]]
# name = "builder"
# endpoint = "tcp://builder.internal:7411"
# auth = "token-env"
# token_env = "HYPERLATTICE_BUILDER_MUX_TOKEN"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_validates_static_nodes() {
        let file = parse_nodes_file(
            r#"
version = 1
[discovery]
tailscale = true
port = 7412
[[nodes]]
name = "buildbox"
endpoint = "tcp://100.64.0.2:7412"
auth = "tailscale"
tags = ["linux", "gpu"]
repositories = ["hyperlattice"]
providers = ["codex"]
max_concurrency = 8
[[nodes]]
name = "sshbox"
endpoint = "ssh://builder@example.com/127.0.0.1:7411"
"#,
        )
        .unwrap();
        assert_eq!(file.nodes.len(), 2);
        assert!(file.discovery.tailscale);
        assert_eq!(file.discovery.port, 7412);
        assert_eq!(
            effective_auth(&file.nodes[0]).unwrap(),
            NodeAuthMethod::Tailscale
        );
        assert_eq!(effective_auth(&file.nodes[1]).unwrap(), NodeAuthMethod::Ssh);
        assert_eq!(
            file.nodes[0].capabilities().unwrap().repositories,
            vec!["hyperlattice"]
        );
    }

    #[test]
    fn rejects_duplicate_names_and_secretless_tcp_entries() {
        assert!(
            parse_nodes_file(
                r#"
[[nodes]]
name = "one"
endpoint = "tcp://198.51.100.2:7411"
"#,
            )
            .is_err()
        );
        assert!(
            parse_nodes_file(
                r#"
[[nodes]]
name = "one"
endpoint = "ssh://example.com"
[[nodes]]
name = "ONE"
endpoint = "ssh://example.org"
"#,
            )
            .is_err()
        );
    }

    #[test]
    fn rejects_reserved_node_names() {
        for name in ["local", "LOCAL", "auto", "Auto"] {
            let text = format!(
                r#"
[[nodes]]
name = "{name}"
endpoint = "ssh://example.com"
"#
            );
            assert!(
                parse_nodes_file(&text).is_err(),
                "{name} should be reserved"
            );
        }
    }

    #[test]
    fn token_env_auth_uses_environment_indirection() {
        let file = parse_nodes_file(
            r#"
[[nodes]]
name = "builder"
endpoint = "tcp://198.51.100.2:7411"
auth = "token-env"
token_env = "HYPERLATTICE_BUILDER_MUX_TOKEN"
"#,
        )
        .unwrap();
        assert_eq!(
            effective_auth(&file.nodes[0]).unwrap(),
            NodeAuthMethod::TokenEnv
        );
    }

    #[test]
    fn detects_tailscale_mesh_endpoint_ranges() {
        assert!(endpoint_is_probably_tailscale("tcp://100.64.0.2:7411"));
        assert!(endpoint_is_probably_tailscale("tcp://100.127.1.2:7411"));
        assert!(endpoint_is_probably_tailscale(
            "tcp://[fd7a:115c:a1e0::2]:7411"
        ));
        assert!(!endpoint_is_probably_tailscale(
            "tcp://[fd7a:115d:a1e0::2]:7411"
        ));
        assert!(!endpoint_is_probably_tailscale("tcp://100.63.255.2:7411"));
        assert!(!endpoint_is_probably_tailscale("tcp://198.51.100.2:7411"));
    }

    #[test]
    fn rejects_out_of_range_tcp_ports() {
        assert!(validate_endpoint("tcp://127.0.0.1:65535").is_ok());
        assert!(validate_endpoint("tcp://127.0.0.1:0").is_err());
        assert!(validate_endpoint("tcp://127.0.0.1:65536").is_err());
        assert!(validate_endpoint("tcp://[fd7a:115c:a1e0::2]:7411").is_ok());
        assert!(validate_endpoint("tcp://fd7a:115c:a1e0::2:7411").is_err());
        assert!(validate_endpoint("tcp://[fd7a:115c:a1e0::2:7411").is_err());
    }

    #[test]
    fn rejects_unknown_config_keys() {
        assert!(
            parse_nodes_file(
                r#"
[discovery]
tailscale = true
unknown_key = true
"#,
            )
            .is_err()
        );
        assert!(
            parse_nodes_file(
                r#"
[[nodes]]
name = "builder"
endpoint = "tcp://100.64.0.2:7411"
repository = ["hyperlattice"]
"#,
            )
            .is_err()
        );
        assert!(
            parse_nodes_file(
                r#"
[discovery]
probe_timeout_ms = 10
"#,
            )
            .is_err()
        );
    }

    #[test]
    fn normalizes_capability_lists_and_rejects_mismatched_token_env() {
        let file = parse_nodes_file(
            r#"
[[nodes]]
name = "builder"
endpoint = "tcp://100.64.0.2:7411"
tags = [" linux ", "GPU", "gpu"]
repositories = [" hyperlattice "]
providers = [" codex ", "codex"]
"#,
        )
        .unwrap();
        assert_eq!(file.nodes[0].tags, vec!["linux", "GPU"]);
        assert_eq!(file.nodes[0].repositories, vec!["hyperlattice"]);
        assert_eq!(file.nodes[0].providers, vec!["codex"]);

        assert!(
            parse_nodes_file(
                r#"
[[nodes]]
name = "builder"
endpoint = "tcp://100.64.0.2:7411"
auth = "tailscale"
token_env = "HYPERLATTICE_MUX_TOKEN"
"#,
            )
            .is_err()
        );
    }
}

use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use hl_core::{
    NodeAccountCapability, NodeAdvertisement, NodeId, NodeIndex, PlacementRequest, UsageState,
    UsageWindow, WorkerPlacement,
};
use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::path::{Path, PathBuf};

#[derive(Debug, Subcommand)]
pub enum NodesCommand {
    #[command(about = "Register a schedulable node and its capabilities")]
    Add {
        name: String,
        #[arg(
            long,
            help = "Remote execution endpoint such as ssh://user@host[:port]"
        )]
        endpoint: Option<String>,
        #[arg(long, default_value = std::env::consts::OS)]
        os: String,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
        #[arg(long = "tag", help = "Capability tag; repeatable")]
        tags: Vec<String>,
        #[arg(
            long = "repo",
            help = "Repository or remote URL available on the node; repeatable"
        )]
        repos: Vec<String>,
        #[arg(
            long = "account",
            help = "Signed-in account as provider:slug (provider may be inferred); repeatable"
        )]
        accounts: Vec<String>,
        #[arg(long, default_value_t = 1)]
        max_concurrency: u32,
        #[arg(long, help = "Replace an existing node with the same name")]
        replace: bool,
    },
    #[command(about = "Update a node's live load, quota, or online state")]
    Update {
        name: String,
        #[arg(long)]
        online: Option<bool>,
        #[arg(long)]
        active_turns: Option<u32>,
        #[arg(long)]
        max_concurrency: Option<u32>,
        #[arg(long, help = "CPU load ratio from 0.0 to 1.0")]
        cpu_load: Option<f32>,
        #[arg(long, help = "Memory load ratio from 0.0 to 1.0")]
        memory_load: Option<f32>,
        #[arg(
            long = "quota",
            help = "Set account quota usage as account=used-percent; repeatable"
        )]
        quotas: Vec<String>,
    },
    #[command(visible_alias = "list", about = "List schedulable nodes")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Show one node advertisement")]
    Status {
        name: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove a schedulable node")]
    Remove { name: String },
    #[command(about = "Choose the best node for placement constraints")]
    Schedule {
        #[arg(
            long = "require",
            help = "Constraint tag:x, repo:x, os:x, arch:x, account:x, provider:x, or quota:n; repeatable"
        )]
        requirements: Vec<String>,
        #[arg(long, help = "Explain rejected nodes and score components")]
        explain: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct NodesFile {
    #[serde(default, rename = "nodes")]
    nodes: Vec<NodeAdvertisement>,
}

fn nodes_file(paths: &Paths) -> PathBuf {
    paths.config.join("nodes.toml")
}

fn load_path(path: &Path) -> Result<Vec<NodeAdvertisement>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(Vec::new());
    };
    let file: NodesFile = toml::from_str(&text)?;
    Ok(file.nodes)
}

pub fn load(paths: &Paths) -> Result<Vec<NodeAdvertisement>> {
    load_path(&nodes_file(paths))
}

fn save(paths: &Paths, nodes: &[NodeAdvertisement]) -> Result<()> {
    std::fs::create_dir_all(&paths.config)?;
    let text = toml::to_string_pretty(&NodesFile {
        nodes: nodes.to_vec(),
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(&paths.config)?;
    temporary.write_all(text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(temporary.path(), std::fs::Permissions::from_mode(0o600))?;
    }
    temporary.persist(nodes_file(paths))?;
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn parse_account(raw: &str) -> Result<NodeAccountCapability> {
    let (provider, slug) = if let Some((provider, slug)) = raw.split_once(':') {
        (provider.trim(), slug.trim())
    } else {
        let slug = raw.trim();
        let provider = slug.split('-').next().unwrap_or_default();
        (provider, slug)
    };
    if provider.is_empty() || slug.is_empty() {
        bail!("account capabilities use provider:slug or a provider-prefixed slug");
    }
    Ok(NodeAccountCapability {
        slug: slug.to_owned(),
        provider: provider.to_owned(),
        usage: None,
    })
}

fn find_mut<'a>(
    nodes: &'a mut [NodeAdvertisement],
    name: &str,
) -> Result<&'a mut NodeAdvertisement> {
    nodes
        .iter_mut()
        .find(|node| node.name.eq_ignore_ascii_case(name))
        .ok_or_else(|| eyre!("node not found: {name}"))
}

fn parse_request(requirements: &[String]) -> Result<PlacementRequest> {
    let mut request = PlacementRequest::default();
    for requirement in requirements {
        request
            .parse_requirement(requirement)
            .map_err(|error| eyre!(error))?;
    }
    Ok(request)
}

fn no_placement_error(outcome: &hl_core::PlacementOutcome) -> eyre::Error {
    let details = outcome
        .rejections
        .iter()
        .take(4)
        .map(|rejection| format!("{}: {}", rejection.node_name, rejection.reasons.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    if details.is_empty() {
        eyre!("no nodes are registered")
    } else {
        eyre!("no node satisfies the placement constraints ({details})")
    }
}

/// Resolves `--node <name|auto>` plus repeatable constraints into persisted
/// worker placement metadata. A missing node selector with no constraints keeps
/// the legacy local execution path.
pub fn resolve_placement(
    config: &Path,
    node: Option<&str>,
    requirements: &[String],
) -> Result<Option<WorkerPlacement>> {
    let selector = node.map(str::trim).filter(|value| !value.is_empty());
    let automatic = selector.is_none_or(|value| value.eq_ignore_ascii_case("auto"))
        && (!requirements.is_empty() || selector.is_some());
    if selector.is_none() && requirements.is_empty() {
        return Ok(None);
    }
    let nodes = load_path(&config.join("nodes.toml"))?;
    if nodes.is_empty() {
        bail!("no schedulable nodes are registered; use `hyperlattice nodes add` first");
    }
    let request = parse_request(requirements)?;
    let shared_constraints = request
        .constraint_labels()
        .iter()
        .map(|value| hl_core::SharedText::from(value.as_str()))
        .collect::<Vec<_>>();
    if automatic {
        let index = NodeIndex::build(&nodes).map_err(|error| eyre!(error))?;
        let outcome = index.place(&request);
        let Some(decision) = outcome.decision else {
            return Err(no_placement_error(&outcome));
        };
        return Ok(Some(WorkerPlacement {
            node: hl_core::SharedText::from(decision.node_name.as_str()),
            automatic: true,
            endpoint: decision.endpoint.as_deref().map(hl_core::SharedText::from),
            constraints: shared_constraints,
        }));
    }
    let Some(selector) = selector else {
        return Ok(None);
    };
    if selector.eq_ignore_ascii_case("local") {
        return Ok(Some(WorkerPlacement {
            node: "local".into(),
            automatic: false,
            endpoint: None,
            constraints: shared_constraints,
        }));
    }
    let node = nodes
        .iter()
        .find(|node| node.name.eq_ignore_ascii_case(selector))
        .ok_or_else(|| eyre!("node not found: {selector}"))?;
    if !requirements.is_empty() {
        let index = NodeIndex::build(std::slice::from_ref(node)).map_err(|error| eyre!(error))?;
        let outcome = index.place(&request);
        if outcome.decision.is_none() {
            return Err(no_placement_error(&outcome));
        }
    }
    Ok(Some(WorkerPlacement {
        node: hl_core::SharedText::from(node.name.as_str()),
        automatic: false,
        endpoint: node.endpoint.as_deref().map(hl_core::SharedText::from),
        constraints: shared_constraints,
    }))
}

pub fn run(paths: &Paths, command: NodesCommand) -> Result<()> {
    match command {
        NodesCommand::Add {
            name,
            endpoint,
            os,
            arch,
            tags,
            repos,
            accounts,
            max_concurrency,
            replace,
        } => {
            if !valid_name(&name) {
                bail!("node names may use ASCII letters, digits, '.', '_' and '-' only");
            }
            if max_concurrency == 0 {
                bail!("--max-concurrency must be greater than zero");
            }
            let mut nodes = load(paths)?;
            if nodes
                .iter()
                .any(|node| node.name.eq_ignore_ascii_case(&name))
                && !replace
            {
                bail!("node already exists: {name}; pass --replace to update it");
            }
            nodes.retain(|node| !node.name.eq_ignore_ascii_case(&name));
            let mut node = NodeAdvertisement {
                id: NodeId::random(),
                name: name.clone(),
                endpoint,
                online: true,
                os,
                arch,
                tags: tags.into_iter().collect(),
                repos: repos.into_iter().collect(),
                accounts: accounts
                    .iter()
                    .map(|account| parse_account(account))
                    .collect::<Result<Vec<_>>>()?,
                max_concurrency,
                active_turns: 0,
                cpu_load: 0.0,
                memory_load: 0.0,
                observed_at: chrono::Utc::now(),
            };
            node.tags = node
                .tags
                .into_iter()
                .map(|value| value.trim().to_owned())
                .collect();
            node.repos = node
                .repos
                .into_iter()
                .map(|value| value.trim().to_owned())
                .collect();
            nodes.push(node);
            save(paths, &nodes)?;
            println!("added {name}");
        }
        NodesCommand::Update {
            name,
            online,
            active_turns,
            max_concurrency,
            cpu_load,
            memory_load,
            quotas,
        } => {
            let mut nodes = load(paths)?;
            let node = find_mut(&mut nodes, &name)?;
            if let Some(value) = online {
                node.online = value;
            }
            if let Some(value) = active_turns {
                node.active_turns = value;
            }
            if let Some(value) = max_concurrency {
                if value == 0 {
                    bail!("--max-concurrency must be greater than zero");
                }
                node.max_concurrency = value;
            }
            if let Some(value) = cpu_load {
                if !(0.0..=1.0).contains(&value) {
                    bail!("--cpu-load must be between 0.0 and 1.0");
                }
                node.cpu_load = value;
            }
            if let Some(value) = memory_load {
                if !(0.0..=1.0).contains(&value) {
                    bail!("--memory-load must be between 0.0 and 1.0");
                }
                node.memory_load = value;
            }
            for quota in quotas {
                let Some((account, used)) = quota.split_once('=') else {
                    bail!("--quota values use account=used-percent");
                };
                let used_pct = used.trim_end_matches('%').parse::<f32>()?;
                if !(0.0..=100.0).contains(&used_pct) {
                    bail!("quota usage must be between 0 and 100 percent");
                }
                let Some(account) = node
                    .accounts
                    .iter_mut()
                    .find(|entry| entry.slug.eq_ignore_ascii_case(account.trim()))
                else {
                    bail!("node {name} does not advertise account {account:?}");
                };
                account.usage = Some(UsageState::Fresh(vec![UsageWindow {
                    label: "manual".into(),
                    used_pct,
                    resets_at: None,
                }]));
            }
            node.observed_at = chrono::Utc::now();
            save(paths, &nodes)?;
            println!("updated {name}");
        }
        NodesCommand::Ls { json } => {
            let nodes = load(paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&nodes)?);
            } else {
                println!("NAME\tONLINE\tOS\tARCH\tLOAD\tCONCURRENCY\tENDPOINT");
                for node in nodes {
                    println!(
                        "{}\t{}\t{}\t{}\t{:.0}%/{:.0}%\t{}/{}\t{}",
                        node.name,
                        if node.online { "yes" } else { "no" },
                        node.os,
                        node.arch,
                        node.cpu_load * 100.0,
                        node.memory_load * 100.0,
                        node.active_turns,
                        node.max_concurrency,
                        node.endpoint.as_deref().unwrap_or("local")
                    );
                }
            }
        }
        NodesCommand::Status { name, json } => {
            let nodes = load(paths)?;
            let node = nodes
                .iter()
                .find(|node| node.name.eq_ignore_ascii_case(&name))
                .ok_or_else(|| eyre!("node not found: {name}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(node)?);
            } else {
                println!("name\t{}", node.name);
                println!("online\t{}", node.online);
                println!("os\t{}", node.os);
                println!("arch\t{}", node.arch);
                println!(
                    "tags\t{}",
                    node.tags.iter().cloned().collect::<Vec<_>>().join(",")
                );
                println!(
                    "repos\t{}",
                    node.repos.iter().cloned().collect::<Vec<_>>().join(",")
                );
                println!(
                    "accounts\t{}",
                    node.accounts
                        .iter()
                        .map(|account| format!("{}:{}", account.provider, account.slug))
                        .collect::<Vec<_>>()
                        .join(",")
                );
                println!(
                    "concurrency\t{}/{}",
                    node.active_turns, node.max_concurrency
                );
                println!("cpu_load\t{:.1}%", node.cpu_load * 100.0);
                println!("memory_load\t{:.1}%", node.memory_load * 100.0);
                println!("endpoint\t{}", node.endpoint.as_deref().unwrap_or("local"));
            }
        }
        NodesCommand::Remove { name } => {
            let mut nodes = load(paths)?;
            let before = nodes.len();
            nodes.retain(|node| !node.name.eq_ignore_ascii_case(&name));
            if nodes.len() == before {
                bail!("node not found: {name}");
            }
            save(paths, &nodes)?;
            println!("removed {name}");
        }
        NodesCommand::Schedule {
            requirements,
            explain,
            json,
        } => {
            let nodes = load(paths)?;
            if nodes.is_empty() {
                bail!("no schedulable nodes are registered; use `hyperlattice nodes add` first");
            }
            let request = parse_request(&requirements)?;
            let index = NodeIndex::build(&nodes).map_err(|error| eyre!(error))?;
            let outcome = index.place(&request);
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
                return Ok(());
            }
            let Some(decision) = outcome.decision else {
                return Err(no_placement_error(&outcome));
            };
            if explain {
                println!("node\t{}", decision.node_name);
                println!(
                    "endpoint\t{}",
                    decision.endpoint.as_deref().unwrap_or("local")
                );
                println!(
                    "score\tquota={} concurrency={:.2} cpu={:.0}% memory={:.0}%",
                    decision
                        .score
                        .quota_headroom_pct
                        .map(|value| format!("{value:.0}%"))
                        .unwrap_or_else(|| "unknown".into()),
                    decision.score.concurrency_ratio,
                    decision.score.cpu_load * 100.0,
                    decision.score.memory_load * 100.0
                );
                println!("matched\t{}", decision.matched_constraints.join(","));
                println!("rejected\t{}", outcome.nodes_rejected);
                for rejection in outcome.rejections {
                    println!("{}\t{}", rejection.node_name, rejection.reasons.join(", "));
                }
            } else {
                println!("{}", decision.node_name);
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshEndpoint {
    pub destination: String,
    pub port: Option<u16>,
}

/// Parses the shell-connection portion of an `ssh://[user@]host[:port]`
/// endpoint. A trailing mux forward path is accepted and ignored because it is
/// part of the mux transport rather than the SSH shell destination.
pub fn parse_ssh_endpoint(endpoint: &str) -> Result<SshEndpoint> {
    let rest = endpoint
        .strip_prefix("ssh://")
        .ok_or_else(|| eyre!("remote execution requires an ssh:// endpoint"))?;
    let target = rest.split('/').next().unwrap_or_default();
    if target.is_empty() || target.bytes().any(|byte| byte.is_ascii_whitespace()) {
        bail!("invalid ssh endpoint target");
    }
    let (login, hostport) = target
        .rsplit_once('@')
        .map_or((None, target), |(login, host)| (Some(login), host));
    let (host, port) = if hostport.starts_with('[') {
        match hostport.split_once(']') {
            Some((host, "")) => (&host[1..], None),
            Some((host, rest)) if rest.starts_with(':') => {
                let port = rest[1..]
                    .parse::<u16>()
                    .map_err(|_| eyre!("invalid ssh endpoint port"))?;
                (&host[1..], Some(port))
            }
            _ => bail!("invalid ssh endpoint host"),
        }
    } else if let Some((host, port)) = hostport.rsplit_once(':')
        && !host.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
    {
        (host, Some(port.parse::<u16>()?))
    } else {
        (hostport, None)
    };
    if host.is_empty() {
        bail!("invalid ssh endpoint host");
    }
    let destination = match login {
        Some(login) if !login.is_empty() => format!("{login}@{host}"),
        _ => host.to_owned(),
    };
    Ok(SshEndpoint { destination, port })
}

pub fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'_' | b'-' | b'.' | b'/' | b':' | b'@' | b'%' | b'+' | b'=' | b','
                )
        })
    {
        return value.to_owned();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for character in value.chars() {
        if character == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(character);
        }
    }
    quoted.push('\'');
    quoted
}

/// Builds the remote shell command used for SSH-placed structured workers.
/// The local orchestrator deliberately does not pass its launch-marker path:
/// output NDJSON is the remote worker's control-plane interface.
pub fn remote_hyperlattice_command(
    cwd: &Path,
    args: &[String],
    env: &std::collections::BTreeMap<String, String>,
) -> String {
    let assignments = env
        .iter()
        .map(|(key, value)| shell_quote(&format!("{key}={value}")))
        .collect::<Vec<_>>()
        .join(" ");
    let arguments = args
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Vec<_>>()
        .join(" ");
    let env_command = if assignments.is_empty() {
        "env".to_owned()
    } else {
        format!("env {assignments}")
    };
    format!(
        "cd {} && if test -x \"$HOME/.local/bin/hyperlattice\"; then exec {} \"$HOME/.local/bin/hyperlattice\" {}; else exec {} hyperlattice {}; fi",
        shell_quote(&cwd.to_string_lossy()),
        env_command,
        arguments,
        env_command,
        arguments
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_capability_infers_provider_prefix() {
        let account = parse_account("codex-main").unwrap();
        assert_eq!(account.provider, "codex");
        assert_eq!(account.slug, "codex-main");
        let account = parse_account("claude:research").unwrap();
        assert_eq!(account.provider, "claude");
        assert_eq!(account.slug, "research");
    }

    #[test]
    fn parses_ssh_shell_endpoints() {
        let endpoint = parse_ssh_endpoint("ssh://builder@example.com:2222/127.0.0.1:7411").unwrap();
        assert_eq!(endpoint.destination, "builder@example.com");
        assert_eq!(endpoint.port, Some(2222));
        let endpoint = parse_ssh_endpoint("ssh://example.com").unwrap();
        assert_eq!(endpoint.destination, "example.com");
        assert_eq!(endpoint.port, None);
    }

    #[test]
    fn shell_quote_protects_remote_commands() {
        assert_eq!(shell_quote("plain-value"), "plain-value");
        assert_eq!(shell_quote("two words"), "'two words'");
        assert_eq!(shell_quote("don't"), "'don'\\''t'");
    }

    #[test]
    fn registry_round_trips_node_advertisements() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temporary.path().join("config"),
            data: temporary.path().join("data"),
        };
        let mut node = NodeAdvertisement::local("builder");
        node.tags.insert("linux".into());
        node.repos.insert("hyperlattice".into());
        node.accounts.push(parse_account("codex-main").unwrap());
        save(&paths, &[node]).unwrap();
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "builder");
        assert!(loaded[0].tags.contains("linux"));
    }
}

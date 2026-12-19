use crate::hosts::{self, RemoteHost};
use crate::node_config::{endpoint_is_probably_tailscale, validate_endpoint};
use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use hl_mux::agents::{AgentCommand, REPORT_PANE_ENV};
use hl_mux::cli::{ConnectionArgs, MuxCommand, ServerCommand};
use hl_mux::wire::{Request, Response, ServerStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

pub const MACHINES_FILE_NAME: &str = "machines.json";
const MACHINES_FILE_VERSION: u32 = 1;
const MAX_LABEL_CHARS: usize = 64;

#[derive(Debug, Subcommand)]
pub enum MachineCommand {
    #[command(about = "Save an SSH target or mux endpoint as a machine")]
    Add {
        #[arg(help = "SSH target (user@host[:port]) or an ssh:// or tcp:// mux endpoint")]
        target: String,
        #[arg(long, help = "Display label; defaults to the machine name")]
        label: Option<String>,
        #[arg(long, help = "Machine name; defaults to the target's host name")]
        name: Option<String>,
        #[arg(
            long,
            help = "Allow tokenless tcp:// access through the peer's Tailscale whois authentication"
        )]
        tailscale: bool,
        #[arg(long, help = "Save without checking that the machine is reachable")]
        no_verify: bool,
        #[arg(long, default_value = "15s", help = "Reachability check timeout")]
        timeout: String,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "ls", about = "List saved machines")]
    List {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Run a fresh noninteractive check of one or all saved machines")]
    Status {
        selector: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long, default_value = "5s", help = "Per-machine check timeout")]
        timeout: String,
    },
    #[command(about = "Re-check a machine, letting SSH prompt, and refresh its cached topology")]
    Reconnect {
        selector: String,
        #[arg(long, default_value = "15s", help = "Mux check timeout")]
        timeout: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Change a machine's label")]
    Rename {
        selector: String,
        #[arg(long)]
        label: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Include a machine in background connections again")]
    Enable {
        selector: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Keep a machine saved but skip it for background connections")]
    Disable {
        selector: String,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Forget a saved machine")]
    Remove {
        selector: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Machine {
    pub name: String,
    pub label: String,
    pub endpoint: String,
    pub transport: &'static str,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineState {
    Online,
    AuthFailed,
    Error,
    Offline,
}

impl MachineState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::AuthFailed => "auth_failed",
            Self::Error => "error",
            Self::Offline => "offline",
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MachineStatus {
    #[serde(flatten)]
    pub machine: Machine,
    pub state: MachineState,
    pub reachable: bool,
    pub error: Option<String>,
    pub version: Option<String>,
    pub sessions: Option<usize>,
    pub panes: Option<usize>,
    pub rtt_ms: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct AddMachine {
    pub target: String,
    pub name: Option<String>,
    pub label: Option<String>,
    pub tailscale: bool,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MachineEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    enabled: bool,
}

impl Default for MachineEntry {
    fn default() -> Self {
        Self {
            label: None,
            enabled: true,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MachinesFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    machines: BTreeMap<String, MachineEntry>,
}

#[derive(Debug, Default)]
struct Catalog {
    hosts: BTreeMap<String, RemoteHost>,
    entries: BTreeMap<String, MachineEntry>,
}

fn machines_file(paths: &Paths) -> std::path::PathBuf {
    paths.config.join(MACHINES_FILE_NAME)
}

fn load_entries(paths: &Paths) -> Result<BTreeMap<String, MachineEntry>> {
    let path = machines_file(paths);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => bail!("could not read {}: {error}", path.display()),
    };
    let file: MachinesFile = serde_json::from_slice(&bytes)
        .map_err(|error| eyre!("invalid {}: {error}", path.display()))?;
    Ok(file.machines)
}

fn save_entries(paths: &Paths, entries: &BTreeMap<String, MachineEntry>) -> Result<()> {
    std::fs::create_dir_all(&paths.config)?;
    let file = MachinesFile {
        version: MACHINES_FILE_VERSION,
        machines: entries
            .iter()
            .filter(|(_, entry)| **entry != MachineEntry::default())
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect(),
    };
    let tmp = paths.config.join(format!("{MACHINES_FILE_NAME}.tmp"));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&file)?)?;
    std::fs::rename(tmp, machines_file(paths))?;
    Ok(())
}

fn load_catalog(paths: &Paths) -> Result<Catalog> {
    let hosts = hosts::load(paths)?;
    let mut entries = load_entries(paths)?;
    entries.retain(|name, _| hosts.contains_key(name));
    Ok(Catalog { hosts, entries })
}

pub(crate) fn disabled_names(paths: &Paths) -> BTreeSet<String> {
    load_entries(paths)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, entry)| !entry.enabled)
        .map(|(name, _)| name)
        .collect()
}

pub(crate) fn forget(paths: &Paths, name: &str) {
    if let Ok(mut entries) = load_entries(paths)
        && entries.remove(name).is_some()
    {
        let _ = save_entries(paths, &entries);
    }
}

fn transport(host: &RemoteHost) -> &'static str {
    if host.endpoint.starts_with("ssh://") {
        "ssh"
    } else if host.tailscale || endpoint_is_probably_tailscale(&host.endpoint) {
        "tailscale"
    } else {
        "tcp"
    }
}

impl Catalog {
    fn entry(&self, name: &str) -> MachineEntry {
        self.entries.get(name).cloned().unwrap_or_default()
    }

    fn label<'a>(&'a self, name: &'a str) -> &'a str {
        self.entries
            .get(name)
            .and_then(|entry| entry.label.as_deref())
            .unwrap_or(name)
    }

    fn machine(&self, name: &str) -> Result<Machine> {
        let host = self
            .hosts
            .get(name)
            .ok_or_else(|| eyre!("unknown machine: {name}"))?;
        Ok(Machine {
            name: host.name.clone(),
            label: self.label(name).to_owned(),
            endpoint: host.endpoint.clone(),
            transport: transport(host),
            enabled: self.entry(name).enabled,
        })
    }

    fn find(&self, selector: &str) -> Result<&str> {
        if let Some((name, _)) = self.hosts.get_key_value(selector) {
            return Ok(name);
        }
        let matches: Vec<&str> = self
            .hosts
            .keys()
            .map(String::as_str)
            .filter(|name| self.label(name) == selector)
            .collect();
        match matches.as_slice() {
            [name] => Ok(name),
            [] => bail!("unknown machine: {selector}"),
            names => bail!(
                "ambiguous machine label {selector:?}: matches {}; use the machine name instead",
                names.join(", ")
            ),
        }
    }

    fn check_label(&self, label: &str, owner: &str) -> Result<String> {
        let label = label.trim();
        if label.is_empty() {
            bail!("machine labels must not be empty");
        }
        if label.chars().count() > MAX_LABEL_CHARS {
            bail!("machine labels are limited to {MAX_LABEL_CHARS} characters");
        }
        if label.chars().any(char::is_control) {
            bail!("machine labels must not contain control characters");
        }
        for other in self.hosts.keys().filter(|name| name.as_str() != owner) {
            if self.label(other) == label {
                bail!("machine label {label:?} is already used by {other}");
            }
            if other == label {
                bail!("machine label {label:?} is the name of another machine");
            }
        }
        Ok(label.to_owned())
    }

    fn set_label(&mut self, name: &str, label: String) {
        let mut entry = self.entry(name);
        entry.label = (label != name).then_some(label);
        self.entries.insert(name.to_owned(), entry);
    }
}

pub fn list_machines(paths: &Paths) -> Result<Vec<Machine>> {
    let catalog = load_catalog(paths)?;
    catalog
        .hosts
        .keys()
        .map(|name| catalog.machine(name))
        .collect()
}

pub fn resolve_machine(paths: &Paths, selector: &str) -> Result<RemoteHost> {
    let catalog = load_catalog(paths)?;
    let name = catalog.find(selector)?;
    if !catalog.entry(name).enabled {
        bail!("machine {name} is disabled; run `hyperlattice machine enable {name}` first");
    }
    Ok(catalog.hosts[name].clone())
}

pub fn rename_machine(paths: &Paths, selector: &str, label: &str) -> Result<Machine> {
    let mut catalog = load_catalog(paths)?;
    let name = catalog.find(selector)?.to_owned();
    let label = catalog.check_label(label, &name)?;
    catalog.set_label(&name, label);
    save_entries(paths, &catalog.entries)?;
    catalog.machine(&name)
}

pub fn set_machine_enabled(paths: &Paths, selector: &str, enabled: bool) -> Result<Machine> {
    let mut catalog = load_catalog(paths)?;
    let name = catalog.find(selector)?.to_owned();
    let mut entry = catalog.entry(&name);
    entry.enabled = enabled;
    catalog.entries.insert(name.clone(), entry);
    save_entries(paths, &catalog.entries)?;
    catalog.machine(&name)
}

pub fn remove_machine(paths: &Paths, selector: &str) -> Result<Machine> {
    let mut catalog = load_catalog(paths)?;
    let name = catalog.find(selector)?.to_owned();
    let machine = catalog.machine(&name)?;
    hosts::remove_host(paths, &name)?;
    catalog.entries.remove(&name);
    save_entries(paths, &catalog.entries)?;
    Ok(machine)
}

fn target_endpoint(target: &str) -> Result<String> {
    let target = target.trim();
    if target.is_empty() {
        bail!("machine target must not be empty");
    }
    let endpoint = if target.contains("://") {
        target.to_owned()
    } else {
        format!("ssh://{target}")
    };
    validate_endpoint(&endpoint)?;
    Ok(endpoint)
}

fn default_machine_name(endpoint: &str) -> Result<String> {
    let host = if endpoint.starts_with("ssh://") {
        let (target, _) = hl_mux::client::ssh_endpoint_target(endpoint)?;
        target
            .rsplit_once('@')
            .map_or(target.as_str(), |(_, host)| host)
            .to_owned()
    } else {
        let address = endpoint.strip_prefix("tcp://").unwrap_or(endpoint);
        let host = address.rsplit_once(':').map_or(address, |(host, _)| host);
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned()
    };
    let name: String = host
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-') {
                character
            } else {
                '-'
            }
        })
        .take(64)
        .collect();
    let name = name.trim_matches('-').to_owned();
    if name.is_empty() {
        bail!("could not derive a machine name from {endpoint}; pass --name");
    }
    Ok(name)
}

fn plan_add(catalog: &Catalog, request: &AddMachine) -> Result<(RemoteHost, String)> {
    let endpoint = target_endpoint(&request.target)?;
    if endpoint.starts_with("tcp://") && !request.tailscale {
        bail!(
            "tcp machines need --tailscale; register token-authenticated tcp hosts with `hyperlattice hosts add --token`"
        );
    }
    let name = match &request.name {
        Some(name) => name.clone(),
        None => default_machine_name(&endpoint)?,
    };
    if name.eq_ignore_ascii_case("local") {
        bail!("the machine name \"local\" is reserved; pass --name");
    }
    if catalog.hosts.contains_key(&name) {
        bail!("machine already exists: {name}; pass --name to save it under another name");
    }
    if let Some(other) = catalog
        .hosts
        .keys()
        .find(|other| catalog.label(other) == name)
    {
        bail!("machine name {name} is already used as the label of {other}; pass --name");
    }
    let label = catalog.check_label(request.label.as_deref().unwrap_or(&name), &name)?;
    let host = RemoteHost {
        name,
        endpoint,
        tags: Vec::new(),
        repos: Vec::new(),
        engine_endpoint: None,
        token: None,
        tailscale: request.tailscale,
    };
    Ok((host, label))
}

pub async fn add_machine(
    paths: &Paths,
    request: AddMachine,
    verify: Option<Duration>,
) -> Result<Machine> {
    let (host, label) = plan_add(&load_catalog(paths)?, &request)?;
    if let Some(timeout) = verify {
        let check = check_host(&host, timeout, true).await;
        if check.state != MachineState::Online {
            bail!(
                "machine check failed ({}): {}; nothing was saved, pass --no-verify to save anyway",
                check.state.as_str(),
                check.error.as_deref().unwrap_or("unknown error")
            );
        }
    }
    let name = host.name.clone();
    hosts::add_host(paths, host.name, host.endpoint, host.tailscale)?;
    let mut catalog = load_catalog(paths)?;
    catalog.entries.remove(&name);
    catalog.set_label(&name, label);
    save_entries(paths, &catalog.entries)?;
    catalog.machine(&name)
}

pub fn classify_failure(error: &str) -> MachineState {
    const AUTH: &[&str] = &[
        "permission denied",
        "authentication failed",
        "too many authentication failures",
        "no supported authentication methods",
        "host key verification failed",
        "identification has changed",
        "rejected the handshake",
        "unauthorized",
    ];
    const OFFLINE: &[&str] = &[
        "connection refused",
        "actively refused",
        "timed out",
        "timeout",
        "could not resolve hostname",
        "name or service not known",
        "nodename nor servname",
        "temporary failure in name resolution",
        "failed to lookup address",
        "no such host",
        "no route to host",
        "network is unreachable",
        "unreachable network",
        "unreachable host",
        "host is down",
    ];
    let error = error.to_ascii_lowercase();
    if AUTH.iter().any(|needle| error.contains(needle)) {
        MachineState::AuthFailed
    } else if OFFLINE.iter().any(|needle| error.contains(needle)) {
        MachineState::Offline
    } else {
        MachineState::Error
    }
}

fn error_text(error: impl std::fmt::Display) -> String {
    error
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

struct HostCheck {
    state: MachineState,
    error: Option<String>,
    server: Option<ServerStatus>,
    rtt_ms: Option<f64>,
}

impl HostCheck {
    fn failed(state: MachineState, error: String) -> Self {
        Self {
            state,
            error: Some(error),
            server: None,
            rtt_ms: None,
        }
    }
}

async fn mux_probe(host: &RemoteHost, autostart: bool) -> Result<ServerStatus> {
    let client = hosts::connect_remote_host(host, autostart).await?;
    let Response::ServerStatus(status) = client.request(Request::ServerStatus).await? else {
        bail!("unexpected remote mux response");
    };
    Ok(status)
}

async fn ssh_check(
    endpoint: &str,
    timeout: Duration,
    interactive: bool,
) -> std::result::Result<(), String> {
    let (target, port) = hl_mux::client::ssh_endpoint_target(endpoint).map_err(error_text)?;
    let mut command = tokio::process::Command::new("ssh");
    command.arg("-T");
    if !interactive {
        command.arg("-o").arg("BatchMode=yes");
    }
    command
        .arg("-o")
        .arg(format!("ConnectTimeout={}", timeout.as_secs().max(1)));
    if let Some(port) = port {
        command.arg("-p").arg(port);
    }
    command.arg(target).arg("exit").kill_on_drop(true);
    if interactive {
        let status = command
            .status()
            .await
            .map_err(|error| format!("could not run ssh: {error}"))?;
        return if status.success() {
            Ok(())
        } else {
            Err(format!("ssh exited with {status}"))
        };
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let output = tokio::time::timeout(timeout + Duration::from_secs(1), command.output())
        .await
        .map_err(|_| format!("ssh timed out after {:.1}s", timeout.as_secs_f64()))?
        .map_err(|error| format!("could not run ssh: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = error_text(String::from_utf8_lossy(&output.stderr));
    if stderr.is_empty() {
        Err(format!("ssh exited with {}", output.status))
    } else {
        Err(stderr)
    }
}

async fn check_host(host: &RemoteHost, timeout: Duration, autostart: bool) -> HostCheck {
    let started = Instant::now();
    let mux_error = match tokio::time::timeout(timeout, mux_probe(host, autostart)).await {
        Ok(Ok(server)) => {
            return HostCheck {
                state: MachineState::Online,
                error: None,
                server: Some(server),
                rtt_ms: Some(started.elapsed().as_secs_f64() * 1000.0),
            };
        }
        Ok(Err(error)) => error_text(format!("{error:#}")),
        Err(_) => format!("timed out after {:.1}s", timeout.as_secs_f64()),
    };
    if host.endpoint.starts_with("ssh://") {
        return match ssh_check(&host.endpoint, timeout, false).await {
            Err(error) => HostCheck::failed(classify_failure(&error), error),
            Ok(()) => HostCheck::failed(
                MachineState::Error,
                format!("ssh login works but the remote mux server is unavailable: {mux_error}"),
            ),
        };
    }
    HostCheck::failed(classify_failure(&mux_error), mux_error)
}

fn machine_status(machine: Machine, check: HostCheck) -> MachineStatus {
    MachineStatus {
        machine,
        state: check.state,
        reachable: check.state == MachineState::Online,
        error: check.error,
        version: check.server.as_ref().map(|server| server.version.clone()),
        sessions: check.server.as_ref().map(|server| server.sessions),
        panes: check.server.as_ref().map(|server| server.panes),
        rtt_ms: check.rtt_ms,
    }
}

pub async fn check_machines(
    paths: &Paths,
    selector: Option<&str>,
    timeout: Duration,
) -> Result<Vec<MachineStatus>> {
    let catalog = load_catalog(paths)?;
    let names: Vec<String> = match selector {
        Some(selector) => vec![catalog.find(selector)?.to_owned()],
        None => catalog.hosts.keys().cloned().collect(),
    };
    let mut tasks = tokio::task::JoinSet::new();
    for (index, name) in names.iter().enumerate() {
        let host = catalog.hosts[name].clone();
        let machine = catalog.machine(name)?;
        tasks.spawn(async move {
            let check = check_host(&host, timeout, false).await;
            (index, machine_status(machine, check))
        });
    }
    let mut statuses = Vec::with_capacity(names.len());
    while let Some(result) = tasks.join_next().await {
        statuses.push(result?);
    }
    statuses.sort_by_key(|(index, _)| *index);
    Ok(statuses.into_iter().map(|(_, status)| status).collect())
}

pub async fn reconnect_machine(
    paths: &Paths,
    selector: &str,
    timeout: Duration,
) -> Result<MachineStatus> {
    let host = resolve_machine(paths, selector)?;
    let machine = load_catalog(paths)?.machine(&host.name)?;
    if host.endpoint.starts_with("ssh://")
        && let Err(error) = ssh_check(&host.endpoint, timeout, true).await
    {
        bail!("ssh connection to {} failed: {error}", machine.name);
    }
    let check = check_host(&host, timeout, false).await;
    if check.state != MachineState::Online {
        bail!(
            "machine {} is {}: {}",
            machine.name,
            check.state.as_str(),
            check.error.as_deref().unwrap_or("unknown error")
        );
    }
    Ok(machine_status(machine, check))
}

fn print_change(action: &str, machine: &Machine, json: bool) -> Result<()> {
    if json {
        let mut value = serde_json::to_value(machine)?;
        if let Some(object) = value.as_object_mut() {
            object.insert("action".into(), action.into());
        }
        println!("{value}");
    } else if machine.label == machine.name {
        println!("{action} {}", machine.name);
    } else {
        println!("{action} {} ({})", machine.name, machine.label);
    }
    Ok(())
}

pub async fn run(paths: &Paths, command: MachineCommand) -> Result<()> {
    match command {
        MachineCommand::Add {
            target,
            label,
            name,
            tailscale,
            no_verify,
            timeout,
            json,
        } => {
            let verify = if no_verify {
                None
            } else {
                Some(hosts::parse_nodes_timeout(&timeout)?)
            };
            let request = AddMachine {
                target,
                name,
                label,
                tailscale,
            };
            let machine = add_machine(paths, request, verify).await?;
            print_change("added", &machine, json)?;
        }
        MachineCommand::List { json } => {
            let machines = list_machines(paths)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&machines)?);
            } else {
                println!("LABEL\tNAME\tENDPOINT\tTRANSPORT\tENABLED");
                for machine in machines {
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        machine.label,
                        machine.name,
                        machine.endpoint,
                        machine.transport,
                        if machine.enabled { "yes" } else { "no" }
                    );
                }
            }
        }
        MachineCommand::Status {
            selector,
            json,
            timeout,
        } => {
            let timeout = hosts::parse_nodes_timeout(&timeout)?;
            let statuses = check_machines(paths, selector.as_deref(), timeout).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&statuses)?);
            } else {
                println!("LABEL\tNAME\tSTATE\tENABLED\tDETAIL");
                for status in statuses {
                    let detail = match (&status.error, &status.version) {
                        (Some(error), _) => error.clone(),
                        (None, Some(version)) => format!(
                            "hyperlattice-mux {version}, {} sessions, {} panes",
                            status.sessions.unwrap_or(0),
                            status.panes.unwrap_or(0)
                        ),
                        (None, None) => String::new(),
                    };
                    println!(
                        "{}\t{}\t{}\t{}\t{}",
                        status.machine.label,
                        status.machine.name,
                        status.state.as_str(),
                        if status.machine.enabled { "yes" } else { "no" },
                        detail
                    );
                }
            }
        }
        MachineCommand::Reconnect {
            selector,
            timeout,
            json,
        } => {
            let timeout = hosts::parse_nodes_timeout(&timeout)?;
            let status = reconnect_machine(paths, &selector, timeout).await?;
            let refresh = hosts::refresh_topology_caches(paths).await;
            if json {
                let mut value = serde_json::to_value(&status)?;
                if let Some(object) = value.as_object_mut() {
                    object.insert("action".into(), "reconnected".into());
                    object.insert("cache_refreshed".into(), refresh.is_ok().into());
                }
                println!("{value}");
            } else {
                println!("reconnected {}: online", status.machine.name);
            }
            if let Err(error) = refresh {
                eprintln!("warning: could not refresh the cached topology: {error}");
            }
        }
        MachineCommand::Rename {
            selector,
            label,
            json,
        } => {
            let machine = rename_machine(paths, &selector, &label)?;
            print_change("renamed", &machine, json)?;
        }
        MachineCommand::Enable { selector, json } => {
            let machine = set_machine_enabled(paths, &selector, true)?;
            print_change("enabled", &machine, json)?;
        }
        MachineCommand::Disable { selector, json } => {
            let machine = set_machine_enabled(paths, &selector, false)?;
            print_change("disabled", &machine, json)?;
        }
        MachineCommand::Remove { selector, json } => {
            let machine = remove_machine(paths, &selector)?;
            print_change("removed", &machine, json)?;
        }
    }
    Ok(())
}

const MUX_FAILURE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const MUX_TOKEN_ENV: &str = "HYPERLATTICE_MUX_TOKEN";

#[derive(Clone, Debug)]
pub struct MachineMuxTarget {
    pub host: RemoteHost,
    pub label: String,
    pub connection: ConnectionArgs,
}

impl MachineMuxTarget {
    fn display(&self) -> String {
        if self.label == self.host.name {
            self.host.name.clone()
        } else {
            format!("{:?} ({})", self.label, self.host.name)
        }
    }
}

pub fn unforwarded_mux_command(command: &MuxCommand) -> Option<&'static str> {
    let MuxCommand::Server { command } = command else {
        return None;
    };
    match command {
        ServerCommand::Run { .. } => Some("mux server run"),
        ServerCommand::Start { .. } => Some("mux server start"),
        ServerCommand::StdioProxy { .. } => Some("mux server stdio-proxy"),
        ServerCommand::ConnectInfo { .. } => Some("mux server connect-info"),
        ServerCommand::Status { .. } | ServerCommand::Stop => None,
    }
}

fn check_machine_flag_conflicts(connection: &ConnectionArgs) -> Result<()> {
    let ConnectionArgs {
        server,
        token,
        host,
    } = connection;
    let conflicts: Vec<&str> = [
        ("--server", server.is_some()),
        ("--token", token.is_some()),
        ("--host", host.is_some()),
    ]
    .into_iter()
    .filter_map(|(flag, set)| set.then_some(flag))
    .collect();
    if !conflicts.is_empty() {
        bail!(
            "--machine cannot be combined with {}; the saved machine already selects the mux server",
            conflicts.join(", ")
        );
    }
    Ok(())
}

fn check_local_context(
    command: &MuxCommand,
    host: &RemoteHost,
    local_pane: Option<&str>,
    env_token_set: bool,
) -> Result<()> {
    if let MuxCommand::Agent {
        command:
            AgentCommand::Start {
                report_to: None,
                no_report: false,
                ..
            },
    } = command
        && local_pane.is_some_and(|pane| !pane.is_empty())
    {
        bail!(
            "--machine with `mux agent start` needs an explicit --report-to or --no-report: ${REPORT_PANE_ENV} names a pane on this machine and is not used as the remote default"
        );
    }
    if env_token_set && host.token.is_none() && host.endpoint.starts_with("ssh://") {
        bail!(
            "${MUX_TOKEN_ENV} is set locally and would be sent to machine {} instead of its SSH-negotiated token; unset it to use --machine",
            host.name
        );
    }
    Ok(())
}

pub fn mux_connection_for_machine(
    paths: &Paths,
    selector: &str,
    command: &MuxCommand,
    connection: &ConnectionArgs,
) -> Result<MachineMuxTarget> {
    check_machine_flag_conflicts(connection)?;
    if let Some(name) = unforwarded_mux_command(command) {
        bail!(
            "--machine does not forward `{name}`; it manages the mux server on this machine. Run it on the machine itself or use `hyperlattice machine status`"
        );
    }
    let host = resolve_machine(paths, selector)?;
    let label = load_catalog(paths)?.label(&host.name).to_owned();
    let connection = hosts::connection_args(&host);
    Ok(MachineMuxTarget {
        host,
        label,
        connection,
    })
}

async fn explain_mux_failure(target: &MachineMuxTarget, error: eyre::Report) -> eyre::Report {
    let check = check_host(&target.host, MUX_FAILURE_PROBE_TIMEOUT, false).await;
    if check.state == MachineState::Online {
        return error;
    }
    eyre!(
        "machine {} is {}: {}\ncommand error: {}",
        target.display(),
        check.state.as_str(),
        check.error.as_deref().unwrap_or("unknown error"),
        error_text(format!("{error:#}"))
    )
}

pub async fn run_mux_on_machine(
    paths: &Paths,
    selector: &str,
    command: MuxCommand,
    connection: ConnectionArgs,
) -> Result<()> {
    let target = mux_connection_for_machine(paths, selector, &command, &connection)?;
    check_local_context(
        &command,
        &target.host,
        std::env::var(REPORT_PANE_ENV).ok().as_deref(),
        std::env::var_os(MUX_TOKEN_ENV).is_some(),
    )?;
    let root = paths.data.join("mux");
    match hl_mux::cli::run_mux(root, command, target.connection.clone()).await {
        Ok(()) => Ok(()),
        Err(error) => Err(explain_mux_failure(&target, error).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> (tempfile::TempDir, Paths) {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        (temp, paths)
    }

    fn closed_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    }

    async fn add(paths: &Paths, target: &str, label: Option<&str>) -> Result<Machine> {
        let request = AddMachine {
            target: target.into(),
            name: None,
            label: label.map(str::to_owned),
            tailscale: target.starts_with("tcp://"),
        };
        add_machine(paths, request, None).await
    }

    #[tokio::test]
    async fn add_derives_name_endpoint_and_default_label() {
        let (_temp, paths) = temp_paths();
        let machine = add(&paths, "roy@workbox:2222", None).await.unwrap();
        assert_eq!(machine.name, "workbox");
        assert_eq!(machine.label, "workbox");
        assert_eq!(machine.endpoint, "ssh://roy@workbox:2222");
        assert_eq!(machine.transport, "ssh");
        assert!(machine.enabled);
        let tcp = add(&paths, "tcp://100.64.0.7:7411", Some("Tail box"))
            .await
            .unwrap();
        assert_eq!(tcp.name, "100.64.0.7");
        assert_eq!(tcp.label, "Tail box");
        assert_eq!(tcp.transport, "tailscale");
        assert_eq!(hosts::load(&paths).unwrap().len(), 2);
        assert_eq!(load_entries(&paths).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn add_rejects_duplicates_and_tokenless_tcp() {
        let (_temp, paths) = temp_paths();
        add(&paths, "workbox", Some("Build machine")).await.unwrap();
        let duplicate = add(&paths, "other@workbox", None).await.unwrap_err();
        assert!(duplicate.to_string().contains("machine already exists"));
        let label = add(&paths, "second", Some("Build machine"))
            .await
            .unwrap_err();
        assert!(label.to_string().contains("already used by workbox"));
        let request = AddMachine {
            target: "tcp://127.0.0.1:7411".into(),
            ..AddMachine::default()
        };
        let tcp = add_machine(&paths, request, None).await.unwrap_err();
        assert!(tcp.to_string().contains("--tailscale"));
        assert_eq!(list_machines(&paths).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn selector_matches_name_or_unique_case_sensitive_label() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", Some("Build machine")).await.unwrap();
        add(&paths, "beta", None).await.unwrap();
        assert_eq!(resolve_machine(&paths, "alpha").unwrap().name, "alpha");
        assert_eq!(
            resolve_machine(&paths, "Build machine").unwrap().name,
            "alpha"
        );
        assert_eq!(resolve_machine(&paths, "beta").unwrap().name, "beta");
        let wrong_case = resolve_machine(&paths, "build machine").unwrap_err();
        assert_eq!(wrong_case.to_string(), "unknown machine: build machine");
        let unknown = resolve_machine(&paths, "gamma").unwrap_err();
        assert_eq!(unknown.to_string(), "unknown machine: gamma");
    }

    #[tokio::test]
    async fn ambiguous_labels_from_a_hand_edited_file_are_rejected() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", None).await.unwrap();
        add(&paths, "beta", None).await.unwrap();
        std::fs::write(
            machines_file(&paths),
            r#"{"version":1,"machines":{"alpha":{"label":"shared"},"beta":{"label":"shared"}}}"#,
        )
        .unwrap();
        let error = resolve_machine(&paths, "shared").unwrap_err().to_string();
        assert!(error.contains("ambiguous machine label"), "{error}");
        assert!(error.contains("alpha, beta"), "{error}");
        assert_eq!(resolve_machine(&paths, "alpha").unwrap().name, "alpha");
    }

    #[tokio::test]
    async fn rename_enforces_unique_labels() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", None).await.unwrap();
        add(&paths, "beta", Some("Beta box")).await.unwrap();
        let taken = rename_machine(&paths, "alpha", "Beta box").unwrap_err();
        assert!(taken.to_string().contains("already used by beta"));
        let name = rename_machine(&paths, "beta", "alpha").unwrap_err();
        assert!(name.to_string().contains("already used by alpha"));
        assert!(rename_machine(&paths, "alpha", "  ").is_err());
        assert!(rename_machine(&paths, "alpha", &"x".repeat(65)).is_err());
        let renamed = rename_machine(&paths, "Beta box", " Lab ").unwrap();
        assert_eq!(renamed.label, "Lab");
        assert_eq!(resolve_machine(&paths, "Lab").unwrap().name, "beta");
        assert!(resolve_machine(&paths, "Beta box").is_err());
        let same = rename_machine(&paths, "beta", "Lab").unwrap();
        assert_eq!(same.label, "Lab");
        let reset = rename_machine(&paths, "beta", "beta").unwrap();
        assert_eq!(reset.label, "beta");
        assert!(load_entries(&paths).unwrap().is_empty());
    }

    #[tokio::test]
    async fn enable_disable_round_trips_through_storage() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", Some("Build machine")).await.unwrap();
        add(&paths, "beta", None).await.unwrap();
        let disabled = set_machine_enabled(&paths, "Build machine", false).unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled_names(&paths), BTreeSet::from(["alpha".to_owned()]));
        let stored: serde_json::Value =
            serde_json::from_slice(&std::fs::read(machines_file(&paths)).unwrap()).unwrap();
        assert_eq!(stored["version"], 1);
        assert_eq!(stored["machines"]["alpha"]["enabled"], false);
        assert_eq!(stored["machines"]["alpha"]["label"], "Build machine");
        assert!(stored["machines"].get("beta").is_none());
        let listed = list_machines(&paths).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|machine| (machine.name.as_str(), machine.enabled))
                .collect::<Vec<_>>(),
            [("alpha", false), ("beta", true)]
        );
        let error = resolve_machine(&paths, "alpha").unwrap_err().to_string();
        assert!(error.contains("machine alpha is disabled"), "{error}");
        let enabled = set_machine_enabled(&paths, "alpha", true).unwrap();
        assert!(enabled.enabled);
        assert_eq!(enabled.label, "Build machine");
        assert!(disabled_names(&paths).is_empty());
        assert_eq!(resolve_machine(&paths, "alpha").unwrap().name, "alpha");
    }

    #[tokio::test]
    async fn removing_a_machine_drops_its_label_and_flag() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", Some("Build machine")).await.unwrap();
        set_machine_enabled(&paths, "alpha", false).unwrap();
        let removed = remove_machine(&paths, "Build machine").unwrap();
        assert_eq!(removed.name, "alpha");
        assert!(hosts::load(&paths).unwrap().is_empty());
        assert!(load_entries(&paths).unwrap().is_empty());
        let again = add(&paths, "alpha", None).await.unwrap();
        assert_eq!(again.label, "alpha");
        assert!(again.enabled);

        set_machine_enabled(&paths, "alpha", false).unwrap();
        hosts::remove_host(&paths, "alpha").unwrap();
        assert!(disabled_names(&paths).is_empty());
    }

    #[tokio::test]
    async fn disabled_machines_are_left_out_of_background_probe_targets() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", None).await.unwrap();
        add(&paths, "beta", None).await.unwrap();
        set_machine_enabled(&paths, "alpha", false).unwrap();
        let names = |targets: Vec<hosts::NodePlacementTarget>| {
            targets
                .into_iter()
                .map(|target| target.host.name)
                .collect::<Vec<_>>()
        };
        let targets = hosts::node_placement_targets(&paths).await.unwrap();
        assert_eq!(names(targets), ["beta"]);
        set_machine_enabled(&paths, "alpha", true).unwrap();
        let targets = hosts::node_placement_targets(&paths).await.unwrap();
        assert_eq!(names(targets), ["alpha", "beta"]);
    }

    #[test]
    fn failures_are_classified_from_error_text() {
        let auth = [
            "roy@workbox: Permission denied (publickey,password).",
            "Received disconnect from 10.0.0.5 port 22:2: Too many authentication failures",
            "Host key verification failed.",
            "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @",
            "mux server rejected the handshake",
        ];
        for error in auth {
            assert_eq!(classify_failure(error), MachineState::AuthFailed, "{error}");
        }
        let offline = [
            "ssh: connect to host 127.0.0.1 port 2222: Connection refused",
            "ssh: connect to host 10.255.255.1 port 22: Connection timed out",
            "ssh: connect to host workbox port 22: Operation timed out",
            "ssh: Could not resolve hostname nosuch.invalid: Name or service not known",
            "ssh: Could not resolve hostname nosuch.invalid: No such host is known.",
            "ssh: connect to host 10.9.9.9 port 22: No route to host",
            "ssh: connect to host 10.9.9.9 port 22: Network is unreachable",
            "Connection refused (os error 111)",
            "No connection could be made because the target machine actively refused it. (os error 10061)",
            "failed to lookup address information: Temporary failure in name resolution",
            "No such host is known. (os error 11001)",
            "timed out after 5.0s",
            "ssh timed out after 5.0s",
        ];
        for error in offline {
            assert_eq!(classify_failure(error), MachineState::Offline, "{error}");
        }
        let other = [
            "unexpected remote mux response",
            "mux server closed during handshake",
            "ssh mux proxy did not return a token",
            "could not run ssh: program not found",
            "kex_exchange_identification: Connection closed by remote host",
            "ssh exited with exit status: 127",
        ];
        for error in other {
            assert_eq!(classify_failure(error), MachineState::Error, "{error}");
        }
    }

    #[test]
    fn states_serialize_as_snake_case() {
        let states = [
            MachineState::Online,
            MachineState::AuthFailed,
            MachineState::Error,
            MachineState::Offline,
        ];
        for state in states {
            assert_eq!(
                serde_json::to_value(state).unwrap(),
                serde_json::Value::from(state.as_str())
            );
        }
    }

    #[tokio::test]
    async fn status_of_a_closed_tcp_port_is_not_online() {
        let (_temp, paths) = temp_paths();
        let target = format!("tcp://127.0.0.1:{}", closed_port());
        add(&paths, &target, Some("closed")).await.unwrap();
        let statuses = check_machines(&paths, Some("closed"), Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(statuses.len(), 1);
        assert!(!statuses[0].reachable);
        assert!(
            matches!(
                statuses[0].state,
                MachineState::Offline | MachineState::Error
            ),
            "{:?}",
            statuses[0]
        );
        assert!(statuses[0].error.is_some());
    }

    #[tokio::test]
    async fn verified_add_does_not_save_an_unreachable_machine() {
        let (_temp, paths) = temp_paths();
        let request = AddMachine {
            target: format!("tcp://127.0.0.1:{}", closed_port()),
            tailscale: true,
            ..AddMachine::default()
        };
        let error = add_machine(&paths, request, Some(Duration::from_secs(5)))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("nothing was saved"), "{error}");
        assert!(list_machines(&paths).unwrap().is_empty());
    }

    #[derive(clap::Parser)]
    struct MuxLine {
        #[command(subcommand)]
        command: MuxCommand,
    }

    fn mux(args: &[&str]) -> MuxCommand {
        use clap::Parser as _;
        MuxLine::parse_from(std::iter::once("mux").chain(args.iter().copied())).command
    }

    #[tokio::test]
    async fn machine_mux_target_resolves_by_name_and_label() {
        let (_temp, paths) = temp_paths();
        add(&paths, "roy@alpha:2222", Some("Build machine"))
            .await
            .unwrap();
        let tcp = format!("tcp://127.0.0.1:{}", closed_port());
        add(&paths, &tcp, Some("Tail")).await.unwrap();
        let command = mux(&["agent", "list"]);
        let none = ConnectionArgs::default();

        for selector in ["alpha", "Build machine"] {
            let target = mux_connection_for_machine(&paths, selector, &command, &none).unwrap();
            assert_eq!(target.host.name, "alpha");
            assert_eq!(target.label, "Build machine");
            assert_eq!(
                target.connection.server.as_deref(),
                Some("ssh://roy@alpha:2222")
            );
            assert_eq!(target.connection.token, None);
            assert_eq!(target.connection.host, None);
            assert_eq!(target.display(), "\"Build machine\" (alpha)");
        }

        let target = mux_connection_for_machine(&paths, "Tail", &command, &none).unwrap();
        let expected = hosts::connection_args(&target.host);
        assert_eq!(target.connection.server.as_deref(), Some(tcp.as_str()));
        assert_eq!(target.connection.server, expected.server);
        assert_eq!(target.connection.token, expected.token);
        assert_eq!(target.connection.token.as_deref(), Some(""));
    }

    #[tokio::test]
    async fn machine_mux_target_rejects_unknown_ambiguous_and_disabled() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", Some("Build machine")).await.unwrap();
        add(&paths, "beta", None).await.unwrap();
        add(&paths, "gamma", None).await.unwrap();
        let command = mux(&["agent", "list"]);
        let none = ConnectionArgs::default();
        let error = |selector: &str| {
            mux_connection_for_machine(&paths, selector, &command, &none)
                .unwrap_err()
                .to_string()
        };

        assert_eq!(error("nope"), "unknown machine: nope");
        set_machine_enabled(&paths, "Build machine", false).unwrap();
        for selector in ["alpha", "Build machine"] {
            let disabled = error(selector);
            assert!(disabled.contains("machine alpha is disabled"), "{disabled}");
        }
        std::fs::write(
            machines_file(&paths),
            r#"{"version":1,"machines":{"beta":{"label":"shared"},"gamma":{"label":"shared"}}}"#,
        )
        .unwrap();
        let ambiguous = error("shared");
        assert!(ambiguous.contains("ambiguous machine label"), "{ambiguous}");
    }

    #[tokio::test]
    async fn machine_mux_target_conflicts_with_explicit_connection_flags() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", None).await.unwrap();
        let command = mux(&["ls"]);
        let cases = [
            (
                ConnectionArgs {
                    server: Some("tcp://127.0.0.1:1".into()),
                    token: Some("secret".into()),
                    host: None,
                },
                "--server, --token",
            ),
            (
                ConnectionArgs {
                    host: Some("alpha".into()),
                    ..ConnectionArgs::default()
                },
                "--host",
            ),
        ];
        for (connection, flags) in cases {
            let error = mux_connection_for_machine(&paths, "alpha", &command, &connection)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&format!("--machine cannot be combined with {flags}")),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn machine_mux_target_classifies_forwarded_commands() {
        let forwarded: &[&[&str]] = &[
            &["agent", "list"],
            &["agent", "start", "a", "--kind", "codex", "--pane", "p"],
            &["pane", "ls"],
            &["window", "ls"],
            &["ls"],
            &["new"],
            &["attach"],
            &["capture"],
            &["send", "x"],
            &["events"],
            &["automation", "ls"],
            &["ping"],
            &["server", "status"],
            &["server", "stop"],
        ];
        for args in forwarded {
            assert_eq!(unforwarded_mux_command(&mux(args)), None, "{args:?}");
        }
        let local: &[(&[&str], &str)] = &[
            (&["server", "run"], "mux server run"),
            (&["server", "start"], "mux server start"),
            (&["server", "stdio-proxy"], "mux server stdio-proxy"),
            (&["server", "connect-info"], "mux server connect-info"),
        ];
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", None).await.unwrap();
        for (args, name) in local {
            let command = mux(args);
            assert_eq!(unforwarded_mux_command(&command), Some(*name));
            let error =
                mux_connection_for_machine(&paths, "alpha", &command, &ConnectionArgs::default())
                    .unwrap_err()
                    .to_string();
            assert!(
                error.contains(&format!("--machine does not forward `{name}`")),
                "{error}"
            );
        }
    }

    #[tokio::test]
    async fn machine_mux_target_does_not_inherit_local_pane_or_token() {
        let (_temp, paths) = temp_paths();
        add(&paths, "alpha", None).await.unwrap();
        let ssh = resolve_machine(&paths, "alpha").unwrap();
        let tcp = RemoteHost {
            endpoint: "tcp://127.0.0.1:1".into(),
            ..ssh.clone()
        };
        let start = mux(&["agent", "start", "a", "--kind", "codex", "--pane", "p"]);
        let explicit = mux(&[
            "agent",
            "start",
            "a",
            "--kind",
            "codex",
            "--pane",
            "p",
            "--report-to",
            "q",
        ]);
        let list = mux(&["agent", "list"]);

        let error = check_local_context(&start, &ssh, Some("local-pane"), false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("explicit --report-to"), "{error}");
        check_local_context(&start, &ssh, None, false).unwrap();
        check_local_context(&start, &ssh, Some(""), false).unwrap();
        check_local_context(&explicit, &ssh, Some("local-pane"), false).unwrap();
        check_local_context(&list, &ssh, Some("local-pane"), false).unwrap();

        let error = check_local_context(&list, &ssh, None, true)
            .unwrap_err()
            .to_string();
        assert!(error.contains("HYPERLATTICE_MUX_TOKEN"), "{error}");
        check_local_context(&list, &tcp, None, true).unwrap();
    }
}

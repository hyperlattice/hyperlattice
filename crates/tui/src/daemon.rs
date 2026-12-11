use crate::paths::Paths;
use clap::{Args, Subcommand};
use eyre::{Context as _, Result, bail, eyre};
use hl_mux::client::MuxClient;
use hl_mux::server::{ListenOptions, NodeOptions, ResizePolicy};
use hl_mux::wire::{Request, Response, ServerStatus};
use serde::Serialize;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

const LAUNCHD_LABEL: &str = "com.hyperlattice.daemon";

#[derive(Clone, Debug, Args)]
pub struct DaemonRunArgs {
    #[arg(long, default_value_t = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))]
    pub host: IpAddr,
    #[arg(long, default_value_t = 0)]
    pub port: u16,
    #[arg(long, default_value_t = hl_mux::model::DEFAULT_SCROLLBACK)]
    pub scrollback: usize,
    #[arg(long, help = "Human-friendly name advertised by this node")]
    pub node_name: Option<String>,
    #[arg(long, help = "Capability tag advertised by this node; repeatable")]
    pub node_tag: Vec<String>,
    #[arg(
        long,
        help = "Bind this daemon to its Tailscale IPv4 address, defaulting to port 7411 and enabling whois auth"
    )]
    pub tailscale: bool,
    #[arg(
        long,
        help = "Allow Tailscale peers on this tailnet to authenticate with whois instead of a token"
    )]
    pub tailscale_auth: bool,
    #[arg(
        long,
        value_enum,
        default_value_t = ResizePolicy::ActiveClient,
        help = "How competing attached clients resize shared panes"
    )]
    pub resize_policy: ResizePolicy,
}

#[derive(Debug, Subcommand)]
pub enum DaemonCommand {
    #[command(about = "Run the local Hyperlattice daemon in the foreground")]
    Run {
        #[command(flatten)]
        args: DaemonRunArgs,
    },
    #[command(about = "Install the local daemon as a macOS launchd agent")]
    Install {
        #[command(flatten)]
        args: DaemonRunArgs,
        #[arg(long, help = "Replace an existing launchd agent")]
        force: bool,
    },
    #[command(about = "Start the local daemon, installing the launchd agent when needed")]
    Start {
        #[command(flatten)]
        args: DaemonRunArgs,
    },
    #[command(about = "Stop the local daemon")]
    Stop,
    #[command(about = "Restart the local daemon")]
    Restart {
        #[command(flatten)]
        args: DaemonRunArgs,
    },
    #[command(about = "Show local daemon and node status")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Rotate large daemon logs and keep one previous generation")]
    RotateLogs,
    #[command(about = "Print recent daemon log output")]
    Logs {
        #[arg(long, default_value_t = 80, help = "Number of recent lines to print")]
        lines: usize,
        #[arg(long, help = "Read the launchd stderr log instead of stdout")]
        error: bool,
    },
    #[command(about = "Diagnose daemon identity, permissions, and launchd state")]
    Doctor {
        #[arg(long)]
        json: bool,
        #[arg(
            long,
            help = "Repair unsafe permissions and stale server state when possible"
        )]
        fix: bool,
    },
    #[command(about = "Remove the macOS launchd agent")]
    Uninstall,
}

fn node_options(args: &DaemonRunArgs) -> NodeOptions {
    NodeOptions {
        name: args.node_name.clone(),
        tags: args.node_tag.clone(),
    }
}

fn tailscale_ipv4() -> Result<IpAddr> {
    let binary = crate::hosts::tailscale_binary();
    let output = std::process::Command::new(&binary)
        .args(["ip", "-4"])
        .output()
        .map_err(|error| {
            eyre!(
                "could not run `{} ip -4`: {error}. Install Tailscale or put tailscale in PATH",
                binary.display()
            )
        })?;
    if !output.status.success() {
        bail!(
            "tailscale ip -4 failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    parse_tailscale_ipv4(&String::from_utf8_lossy(&output.stdout))
}

fn parse_tailscale_ipv4(stdout: &str) -> Result<IpAddr> {
    let address = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| eyre!("tailscale did not report an IPv4 address"))?;
    Ok(IpAddr::V4(address.parse().map_err(|_| {
        eyre!("tailscale reported invalid IPv4 address `{address}`")
    })?))
}

fn listen_options(args: &DaemonRunArgs) -> Result<ListenOptions> {
    let mut options = ListenOptions {
        host: args.host,
        port: args.port,
        tailscale_auth: args.tailscale_auth,
        resize_policy: args.resize_policy,
    };
    if args.tailscale {
        options.host = tailscale_ipv4()?;
        if options.port == 0 {
            options.port = 7411;
        }
        options.tailscale_auth = true;
    }
    Ok(options)
}

fn xml_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn launchd_plist(
    label: &str,
    program_arguments: &[PathBuf],
    stdout: &Path,
    stderr: &Path,
) -> String {
    let arguments = program_arguments
        .iter()
        .map(|arg| {
            format!(
                "        <string>{}</string>\n",
                xml_escape(&arg.to_string_lossy())
            )
        })
        .collect::<String>();
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "    <key>Label</key>\n",
            "    <string>{}</string>\n",
            "    <key>ProgramArguments</key>\n",
            "    <array>\n",
            "{}",
            "    </array>\n",
            "    <key>RunAtLoad</key>\n",
            "    <true/>\n",
            "    <key>KeepAlive</key>\n",
            "    <true/>\n",
            "    <key>StandardOutPath</key>\n",
            "    <string>{}</string>\n",
            "    <key>StandardErrorPath</key>\n",
            "    <string>{}</string>\n",
            "    <key>ProcessType</key>\n",
            "    <string>Background</string>\n",
            "</dict>\n",
            "</plist>\n"
        ),
        xml_escape(label),
        arguments,
        xml_escape(&stdout.to_string_lossy()),
        xml_escape(&stderr.to_string_lossy()),
    )
}

const MAX_DAEMON_LOG_BYTES: u64 = 1024 * 1024;

fn rotate_log_if_needed(path: &Path) -> Result<bool> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Ok(false);
    };
    if metadata.len() <= MAX_DAEMON_LOG_BYTES {
        return Ok(false);
    }
    let rotated = path.with_file_name(format!(
        "{}.1",
        path.file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_default()
    ));
    if rotated.exists() {
        std::fs::remove_file(&rotated)?;
    }
    std::fs::rename(path, rotated)?;
    Ok(true)
}

fn rotate_daemon_logs(paths: &Paths) -> Result<usize> {
    let mut rotated = 0;
    for name in ["daemon.log", "daemon.error.log"] {
        if rotate_log_if_needed(&paths.data.join(name))? {
            rotated += 1;
        }
    }
    Ok(rotated)
}

fn daemon_arguments(paths: &Paths, args: &DaemonRunArgs) -> Result<Vec<PathBuf>> {
    let executable = std::env::current_exe().context("could not resolve the current executable")?;
    let mut arguments = vec![
        executable,
        PathBuf::from("--config-dir"),
        paths.config.clone(),
        PathBuf::from("--data-dir"),
        paths.data.clone(),
        PathBuf::from("daemon"),
        PathBuf::from("run"),
        PathBuf::from("--host"),
        PathBuf::from(args.host.to_string()),
        PathBuf::from("--port"),
        PathBuf::from(args.port.to_string()),
        PathBuf::from("--scrollback"),
        PathBuf::from(args.scrollback.to_string()),
    ];
    if args.tailscale {
        arguments.push(PathBuf::from("--tailscale"));
    }
    if args.tailscale_auth {
        arguments.push(PathBuf::from("--tailscale-auth"));
    }
    arguments.push(PathBuf::from("--resize-policy"));
    arguments.push(PathBuf::from(args.resize_policy.as_str()));
    if let Some(name) = &args.node_name {
        arguments.push(PathBuf::from("--node-name"));
        arguments.push(PathBuf::from(name));
    }
    for tag in &args.node_tag {
        arguments.push(PathBuf::from("--node-tag"));
        arguments.push(PathBuf::from(tag));
    }
    Ok(arguments)
}

fn launchd_agent_path() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| eyre!("could not resolve the home directory"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn write_owner_only(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("plist.tmp");
    std::fs::write(&tmp, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)?;
    Ok(())
}

fn desired_launchd_plist(paths: &Paths, args: &DaemonRunArgs) -> Result<String> {
    let stdout = paths.data.join("daemon.log");
    let stderr = paths.data.join("daemon.error.log");
    Ok(launchd_plist(
        LAUNCHD_LABEL,
        &daemon_arguments(paths, args)?,
        &stdout,
        &stderr,
    ))
}

#[cfg(target_os = "macos")]
fn launchd_plist_current(paths: &Paths, args: &DaemonRunArgs) -> Result<bool> {
    let plist = launchd_agent_path()?;
    let Ok(existing) = std::fs::read_to_string(&plist) else {
        return Ok(false);
    };
    Ok(existing == desired_launchd_plist(paths, args)?)
}

fn install_launchd(paths: &Paths, args: &DaemonRunArgs, force: bool) -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        bail!(
            "daemon install currently supports macOS launchd; use `hyperlattice daemon start` on this platform"
        );
    }
    if args.tailscale {
        let _ = tailscale_ipv4()?;
    }
    let plist = launchd_agent_path()?;
    if plist.exists() && !force {
        bail!(
            "launchd agent already exists at {}; pass --force to replace it",
            plist.display()
        );
    }
    write_owner_only(&plist, &desired_launchd_plist(paths, args)?)?;
    println!("installed {}", plist.display());
    Ok(plist)
}

#[cfg(target_os = "macos")]
fn user_id() -> Result<String> {
    let output = std::process::Command::new("id")
        .arg("-u")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        bail!("could not resolve the current user id");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "macos")]
fn launchctl(arguments: &[&str]) -> Result<std::process::Output> {
    Ok(std::process::Command::new("launchctl")
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .output()?)
}

#[cfg(target_os = "macos")]
fn launchd_service_target() -> Result<String> {
    Ok(format!("gui/{}/{}", user_id()?, LAUNCHD_LABEL))
}

#[cfg(target_os = "macos")]
fn start_launchd(paths: &Paths, args: &DaemonRunArgs) -> Result<()> {
    let plist = launchd_agent_path()?;
    if !plist.exists() {
        install_launchd(paths, args, false)?;
    } else if !launchd_plist_current(paths, args)? {
        let _ = stop_launchd()?;
        install_launchd(paths, args, true)?;
        println!("updated {}", plist.display());
    }
    let domain = format!("gui/{}", user_id()?);
    let service = launchd_service_target()?;
    let plist_text = plist.to_string_lossy().into_owned();
    let bootstrap = launchctl(&["bootstrap", &domain, &plist_text])?;
    if !bootstrap.status.success() {
        let bootstrap_error = String::from_utf8_lossy(&bootstrap.stderr).trim().to_owned();
        let kickstart = launchctl(&["kickstart", "-k", &service])?;
        if !kickstart.status.success() {
            let kickstart_error = String::from_utf8_lossy(&kickstart.stderr).trim().to_owned();
            bail!("could not start the launchd daemon: {bootstrap_error}; {kickstart_error}");
        }
    }
    println!("started {LAUNCHD_LABEL}");
    Ok(())
}

#[cfg(target_os = "macos")]
fn stop_launchd() -> Result<bool> {
    let service = launchd_service_target()?;
    let output = launchctl(&["bootout", &service])?;
    if output.status.success() {
        println!("stopped {LAUNCHD_LABEL}");
        return Ok(true);
    }
    let error = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if error.contains("No such process") || error.contains("Could not find") {
        return Ok(false);
    }
    bail!("could not stop the launchd daemon: {error}")
}

#[cfg(target_os = "macos")]
fn launchd_loaded() -> bool {
    launchd_service_target().is_ok_and(|service| {
        launchctl(&["print", &service]).is_ok_and(|output| output.status.success())
    })
}

#[derive(Clone, Debug, Serialize)]
struct DaemonStatusReport {
    platform: String,
    launchd_agent: Option<String>,
    launchd_loaded: bool,
    server: Option<ServerStatus>,
    error: Option<String>,
}

async fn status(paths: &Paths, json: bool) -> Result<()> {
    let launchd_agent = if cfg!(target_os = "macos") {
        launchd_agent_path()
            .ok()
            .filter(|path| path.exists())
            .map(|path| path.display().to_string())
    } else {
        None
    };
    #[cfg(target_os = "macos")]
    let launchd_loaded = launchd_loaded();
    #[cfg(not(target_os = "macos"))]
    let launchd_loaded = false;
    let root = paths.data.join("mux");
    let server = match MuxClient::connect_root(&root, false).await {
        Ok(client) => match client.request(Request::ServerStatus).await {
            Ok(Response::ServerStatus(status)) => Some(status),
            Ok(_) => None,
            Err(_) => None,
        },
        Err(_) => None,
    };
    let report = DaemonStatusReport {
        platform: format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
        launchd_agent,
        launchd_loaded,
        error: None,
        server,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    println!("platform: {}", report.platform);
    if let Some(agent) = &report.launchd_agent {
        println!("launchd agent: {agent}");
    } else if cfg!(target_os = "macos") {
        println!("launchd agent: not installed");
    }
    if cfg!(target_os = "macos") {
        println!(
            "launchd: {}",
            if report.launchd_loaded {
                "running"
            } else {
                "not running"
            }
        );
    }
    if let Some(server) = &report.server {
        println!("server: online");
        println!("endpoint: {}", server.endpoint);
        println!("pid: {}", server.pid);
        if let Some(node) = &server.node {
            println!("node: {} ({})", node.name, node.id.short());
            println!("platform: {} {}", node.os, node.arch);
            if !node.tags.is_empty() {
                println!("tags: {}", node.tags.join(","));
            }
        }
        println!("sessions: {}", server.sessions);
        println!("panes: {}", server.panes);
        if let Some(bytes) = server.memory_bytes {
            println!("memory: {:.1} MiB", bytes as f64 / 1024.0 / 1024.0);
        }
    } else {
        println!("server: offline");
    }
    Ok(())
}

fn tail_text(path: &Path, lines: usize) -> Result<String> {
    const MAX_TAIL_READ: u64 = 256 * 1024;
    let mut file =
        std::fs::File::open(path).with_context(|| format!("could not open {}", path.display()))?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(MAX_TAIL_READ);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut rows: Vec<&str> = text.lines().collect();
    if start != 0 && !rows.is_empty() {
        rows.remove(0);
    }
    let rows = rows
        .into_iter()
        .rev()
        .take(lines.clamp(1, 10_000))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>();
    Ok(rows.join("\n"))
}

fn logs(paths: &Paths, lines: usize, error: bool) -> Result<()> {
    let name = if error {
        "daemon.error.log"
    } else {
        "daemon.log"
    };
    let path = paths.data.join(name);
    if !path.exists() {
        bail!(
            "{} does not exist; launchd writes it after `hyperlattice daemon start`",
            path.display()
        );
    }
    println!("==> {} <==", path.display());
    let text = tail_text(&path, lines)?;
    if !text.is_empty() {
        println!("{text}");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize)]
struct DoctorCheck {
    name: String,
    status: String,
    detail: String,
}

impl DoctorCheck {
    fn new(name: impl Into<String>, status: &str, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status: status.into(),
            detail: detail.into(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
struct DoctorReport {
    ok: bool,
    warnings: usize,
    failures: usize,
    checks: Vec<DoctorCheck>,
}

fn private_file_check(path: &Path, fix: bool) -> DoctorCheck {
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| "state file".into());
    if !path.exists() {
        return DoctorCheck::new(
            format!("{file} permissions"),
            "warn",
            format!("{} does not exist", path.display()),
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = path
            .metadata()
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0o777);
        if mode & 0o077 == 0 {
            return DoctorCheck::new(
                format!("{file} permissions"),
                "pass",
                format!("{} is owner-only", path.display()),
            );
        }
        if fix && std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_ok() {
            return DoctorCheck::new(
                format!("{file} permissions"),
                "pass",
                format!("{} was repaired to owner-only", path.display()),
            );
        }
        DoctorCheck::new(
            format!("{file} permissions"),
            "fail",
            format!(
                "{} is mode {:o}; expected owner-only{}",
                path.display(),
                mode & 0o777,
                if fix {
                    " (automatic repair failed)"
                } else {
                    "; run `hyperlattice daemon doctor --fix`"
                }
            ),
        )
    }
    #[cfg(not(unix))]
    DoctorCheck::new(
        format!("{file} permissions"),
        "warn",
        "permission inspection is unavailable on this platform",
    )
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success() && !output.stdout.is_empty())
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    true
}

fn endpoint_ip(endpoint: &str) -> Option<IpAddr> {
    let authority = endpoint.strip_prefix("tcp://")?;
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next()?
    } else {
        authority.rsplit_once(':')?.0
    };
    host.parse().ok()
}

fn tailscale_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let octets = address.octets();
            octets[0] == 100 && (64..128).contains(&octets[1])
        }
        IpAddr::V6(address) => {
            let segments = address.segments();
            segments[..3] == [0xfd7a, 0x115c, 0xa1e0]
        }
    }
}

fn endpoint_check(endpoint: &str, tailscale_auth: bool) -> DoctorCheck {
    let loopback = endpoint.starts_with("tcp://127.")
        || endpoint.starts_with("tcp://localhost")
        || endpoint.starts_with("tcp://[::1]");
    if loopback {
        DoctorCheck::new(
            "network exposure",
            "pass",
            format!("{endpoint} is loopback-only"),
        )
    } else if tailscale_auth && endpoint_ip(endpoint).is_some_and(tailscale_address) {
        DoctorCheck::new(
            "network exposure",
            "pass",
            format!("{endpoint} is a Tailscale address using whois authentication"),
        )
    } else {
        DoctorCheck::new(
            "network exposure",
            "warn",
            format!(
                "{endpoint} may be reachable remotely; mux TCP is authenticated but not encrypted"
            ),
        )
    }
}

async fn query_server_status(paths: &Paths) -> Option<ServerStatus> {
    let client = MuxClient::connect_root(&paths.data.join("mux"), false)
        .await
        .ok()?;
    match client.request(Request::ServerStatus).await.ok()? {
        Response::ServerStatus(status) => Some(status),
        _ => None,
    }
}

async fn doctor(paths: &Paths, json: bool, fix: bool) -> Result<()> {
    let root = paths.data.join("mux");
    let mut checks = vec![DoctorCheck::new(
        "platform",
        "pass",
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH),
    )];

    let node_path = hl_mux::server::node_file(&root);
    if node_path.exists()
        && std::fs::read(&node_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<hl_mux::model::NodeInfo>(&bytes).ok())
            .is_some()
    {
        checks.push(DoctorCheck::new(
            "node identity",
            "pass",
            format!("{} is present and valid", node_path.display()),
        ));
    } else {
        checks.push(DoctorCheck::new(
            "node identity",
            "fail",
            format!("{} is missing or invalid", node_path.display()),
        ));
    }
    checks.push(private_file_check(&root.join("node.json"), fix));
    checks.push(private_file_check(&root.join("server.json"), fix));
    checks.push(private_file_check(&paths.config.join("hosts.json"), fix));
    checks.push(private_file_check(&paths.data.join("node-cache.json"), fix));
    let host_session_cache = paths.data.join("host-session-cache.json");
    if host_session_cache.exists() {
        checks.push(private_file_check(&host_session_cache, fix));
    }
    let control_socket = root.join("control.sock");
    if control_socket.exists() {
        checks.push(private_file_check(&control_socket, fix));
    }

    if let Some(server) = query_server_status(paths).await {
        checks.push(DoctorCheck::new(
            "server",
            "pass",
            format!("online at {} with pid {}", server.endpoint, server.pid),
        ));
        checks.push(endpoint_check(
            &server.endpoint,
            server
                .capabilities
                .iter()
                .any(|capability| capability == "tailscale_auth"),
        ));
        if let Some(node) = &server.node {
            checks.push(DoctorCheck::new(
                "node advertisement",
                "pass",
                format!(
                    "{} ({}) on {} {}",
                    node.name,
                    node.id.short(),
                    node.os,
                    node.arch
                ),
            ));
        } else {
            checks.push(DoctorCheck::new(
                "node advertisement",
                "fail",
                "server status did not include node identity",
            ));
        }
        if server.memory_bytes.is_some() {
            checks.push(DoctorCheck::new(
                "memory reporting",
                "pass",
                "server reports resident memory",
            ));
        } else {
            checks.push(DoctorCheck::new(
                "memory reporting",
                "warn",
                "server does not report resident memory on this platform",
            ));
        }
    } else {
        if let Some(file) = hl_mux::server::read_server_file(&root) {
            if pid_alive(file.pid) {
                checks.push(DoctorCheck::new(
                    "stale server state",
                    "warn",
                    format!(
                        "server pid {} exists but did not answer; check `daemon logs --error`",
                        file.pid
                    ),
                ));
            } else if fix && std::fs::remove_file(hl_mux::server::server_file(&root)).is_ok() {
                checks.push(DoctorCheck::new(
                    "stale server state",
                    "pass",
                    format!(
                        "removed server.json for dead pid {}; run `daemon start` to recreate it",
                        file.pid
                    ),
                ));
            } else {
                checks.push(DoctorCheck::new(
                    "stale server state",
                    "fail",
                    format!(
                        "server.json points at dead pid {}; run `daemon doctor --fix`",
                        file.pid
                    ),
                ));
            }
        }
        checks.push(DoctorCheck::new(
            "server",
            "fail",
            "mux server is offline or did not answer ServerStatus",
        ));
    }

    #[cfg(target_os = "macos")]
    {
        let installed = launchd_agent_path().ok().is_some_and(|path| path.exists());
        let loaded = launchd_loaded();
        match (installed, loaded) {
            (true, true) => checks.push(DoctorCheck::new(
                "launchd",
                "pass",
                format!("{LAUNCHD_LABEL} is installed and running"),
            )),
            (false, false) => checks.push(DoctorCheck::new(
                "launchd",
                "warn",
                "launchd agent is not installed; foreground/manual daemon mode is active or the daemon is stopped",
            )),
            (true, false) => checks.push(DoctorCheck::new(
                "launchd",
                "warn",
                "launchd agent is installed but not currently loaded",
            )),
            (false, true) => checks.push(DoctorCheck::new(
                "launchd",
                "warn",
                "launchd service is loaded but its plist file is missing",
            )),
        }
    }

    let failures = checks.iter().filter(|check| check.status == "fail").count();
    let warnings = checks.iter().filter(|check| check.status == "warn").count();
    let report = DoctorReport {
        ok: failures == 0,
        warnings,
        failures,
        checks,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for check in &report.checks {
            println!("[{}] {}: {}", check.status, check.name, check.detail);
        }
        println!(
            "doctor: {} failure(s), {} warning(s)",
            report.failures, report.warnings
        );
    }
    if !report.ok {
        bail!("daemon doctor found {} failure(s)", report.failures);
    }
    Ok(())
}

async fn wait_for_server(root: &std::path::Path) -> Result<ServerStatus> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(root, false).await
            && let Ok(Response::ServerStatus(status)) = client.request(Request::ServerStatus).await
        {
            return Ok(status);
        }
        if std::time::Instant::now() >= deadline {
            bail!("daemon started but did not answer within 5 seconds");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn start(paths: &Paths, args: &DaemonRunArgs) -> Result<()> {
    let rotated = rotate_daemon_logs(paths)?;
    if rotated > 0 {
        println!("rotated {rotated} daemon log(s)");
    }
    #[cfg(target_os = "macos")]
    {
        start_launchd(paths, args)?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        hl_mux::server::start_detached_with_node(
            &paths.data.join("mux"),
            listen_options(args)?,
            node_options(args),
        )
        .await?;
    }
    let status = wait_for_server(&paths.data.join("mux")).await?;
    if let Some(node) = status.node {
        println!(
            "node `{}` ({}) online at {}",
            node.name,
            node.id.short(),
            status.endpoint
        );
    } else {
        println!("daemon online at {}", status.endpoint);
    }
    if args.tailscale_auth {
        println!(
            "register this node from another tailnet machine with `hyperlattice hosts discover --add`"
        );
    }
    Ok(())
}

async fn stop_server(paths: &Paths) -> Result<bool> {
    let Ok(client) = MuxClient::connect_root(&paths.data.join("mux"), false).await else {
        return Ok(false);
    };
    let _ = client.request(Request::ServerStop).await?;
    println!("stopped the local daemon");
    Ok(true)
}

async fn stop(paths: &Paths) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let launchd = stop_launchd()?;
        let server = stop_server(paths).await?;
        if !launchd && !server {
            println!("daemon is not running");
        }
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        if stop_server(paths).await? {
            Ok(())
        } else {
            println!("daemon is not running");
            Ok(())
        }
    }
}

pub async fn run(paths: &Paths, command: DaemonCommand) -> Result<()> {
    match command {
        DaemonCommand::Run { args } => {
            hl_mux::server::run_server_with_node(
                paths.data.join("mux"),
                args.scrollback,
                listen_options(&args)?,
                node_options(&args),
            )
            .await
        }
        DaemonCommand::Install { args, force } => {
            install_launchd(paths, &args, force)?;
            Ok(())
        }
        DaemonCommand::Start { args } => start(paths, &args).await,
        DaemonCommand::Stop => stop(paths).await,
        DaemonCommand::Restart { args } => {
            stop(paths).await?;
            start(paths, &args).await
        }
        DaemonCommand::Status { json } => status(paths, json).await,
        DaemonCommand::RotateLogs => {
            let rotated = rotate_daemon_logs(paths)?;
            if rotated == 0 {
                println!("daemon logs are below the rotation threshold");
            } else {
                println!("rotated {rotated} daemon log(s)");
            }
            Ok(())
        }
        DaemonCommand::Logs { lines, error } => logs(paths, lines, error),
        DaemonCommand::Doctor { json, fix } => doctor(paths, json, fix).await,
        DaemonCommand::Uninstall => {
            #[cfg(target_os = "macos")]
            {
                let _ = stop_launchd();
                let plist = launchd_agent_path()?;
                if plist.exists() {
                    std::fs::remove_file(&plist)?;
                    println!("removed {}", plist.display());
                } else {
                    println!("launchd agent is not installed");
                }
                Ok(())
            }
            #[cfg(not(target_os = "macos"))]
            {
                bail!("daemon uninstall currently supports macOS launchd")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_escapes_arguments_and_includes_daemon_command() {
        let paths = Paths {
            config: PathBuf::from("/tmp/hl config"),
            data: PathBuf::from("/tmp/hl data"),
        };
        let args = DaemonRunArgs {
            host: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port: 7411,
            scrollback: 2000,
            node_name: Some("Roy's Mac".into()),
            node_tag: vec!["macos".into()],
            tailscale: true,
            tailscale_auth: true,
            resize_policy: ResizePolicy::Smallest,
        };
        let argv = daemon_arguments(&paths, &args).unwrap();
        assert!(argv.iter().any(|arg| arg == Path::new("daemon")));
        assert!(argv.iter().any(|arg| arg == Path::new("Roy's Mac")));
        let plist = launchd_plist(
            LAUNCHD_LABEL,
            &argv,
            Path::new("/tmp/out.log"),
            Path::new("/tmp/err.log"),
        );
        assert!(plist.contains("RunAtLoad"));
        assert!(plist.contains("Roy&apos;s Mac"));
        assert!(plist.contains("--node-tag"));
        assert!(plist.contains("--tailscale"));
        assert!(plist.contains("smallest"));
    }

    #[test]
    fn tailscale_ipv4_parser_uses_the_first_nonempty_line() {
        assert_eq!(
            parse_tailscale_ipv4("\n100.64.1.2\n").unwrap(),
            IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 1, 2))
        );
        assert!(parse_tailscale_ipv4("not-an-ip").is_err());
        assert!(parse_tailscale_ipv4("").is_err());
    }

    #[test]
    fn endpoint_exposure_recognizes_tailscale_whois_addresses() {
        let tailscale = endpoint_check("tcp://100.64.1.2:7411", true);
        assert_eq!(tailscale.status, "pass");
        let public = endpoint_check("tcp://192.0.2.10:7411", true);
        assert_eq!(public.status, "warn");
        let no_auth = endpoint_check("tcp://100.64.1.2:7411", false);
        assert_eq!(no_auth.status, "warn");
        assert_eq!(
            endpoint_ip("tcp://[fd7a:115c:a1e0::1]:7411"),
            Some(IpAddr::V6("fd7a:115c:a1e0::1".parse().unwrap()))
        );
    }

    #[test]
    fn xml_escapes_all_plist_metacharacters() {
        assert_eq!(xml_escape("<&>\"'"), "&lt;&amp;&gt;&quot;&apos;");
    }

    #[test]
    fn log_tail_is_bounded_and_preserves_recent_line_order() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("daemon.log");
        let input = (0..5000)
            .map(|line| format!("line-{line}"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, input).unwrap();
        let tail = tail_text(&path, 3).unwrap();
        assert_eq!(tail, "line-4997\nline-4998\nline-4999");
    }

    #[test]
    fn daemon_logs_rotate_only_after_one_mebibyte() {
        let temporary = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temporary.path().join("config"),
            data: temporary.path().join("data"),
        };
        std::fs::create_dir_all(&paths.data).unwrap();
        let log = paths.data.join("daemon.log");
        std::fs::write(&log, vec![b'x'; 1024]).unwrap();
        assert_eq!(rotate_daemon_logs(&paths).unwrap(), 0);
        assert!(log.exists());
        std::fs::write(&log, vec![b'x'; 1024 * 1024 + 1]).unwrap();
        assert_eq!(rotate_daemon_logs(&paths).unwrap(), 1);
        assert!(!log.exists());
        assert_eq!(
            std::fs::metadata(paths.data.join("daemon.log.1"))
                .unwrap()
                .len(),
            1024 * 1024 + 1
        );
    }

    #[cfg(unix)]
    #[test]
    fn doctor_fix_repairs_state_file_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("server.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let unfixed = private_file_check(&path, false);
        assert_eq!(unfixed.status, "fail");
        assert!(unfixed.detail.contains("doctor --fix"));
        let fixed = private_file_check(&path, true);
        assert_eq!(fixed.status, "pass");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

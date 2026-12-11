use crate::paths::Paths;
use clap::{Args, Subcommand};
use eyre::{Context as _, Result, bail, eyre};
use hl_mux::client::MuxClient;
use hl_mux::server::{ListenOptions, NodeOptions};
use hl_mux::wire::{Request, Response, ServerStatus};
use serde::Serialize;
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
    #[command(about = "Remove the macOS launchd agent")]
    Uninstall,
}

fn node_options(args: &DaemonRunArgs) -> NodeOptions {
    NodeOptions {
        name: args.node_name.clone(),
        tags: args.node_tag.clone(),
    }
}

fn listen_options(args: &DaemonRunArgs) -> ListenOptions {
    ListenOptions {
        host: args.host,
        port: args.port,
    }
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

fn install_launchd(paths: &Paths, args: &DaemonRunArgs, force: bool) -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        bail!(
            "daemon install currently supports macOS launchd; use `hyperlattice daemon start` on this platform"
        );
    }
    let plist = launchd_agent_path()?;
    if plist.exists() && !force {
        bail!(
            "launchd agent already exists at {}; pass --force to replace it",
            plist.display()
        );
    }
    let stdout = paths.data.join("daemon.log");
    let stderr = paths.data.join("daemon.error.log");
    let text = launchd_plist(
        LAUNCHD_LABEL,
        &daemon_arguments(paths, args)?,
        &stdout,
        &stderr,
    );
    write_owner_only(&plist, &text)?;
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
    let launchd_loaded = cfg!(target_os = "macos") && launchd_loaded();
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

async fn wait_for_server(root: &std::path::Path) -> Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Ok(client) = MuxClient::connect_root(root, false).await
            && let Ok(Response::ServerStatus(_)) = client.request(Request::ServerStatus).await
        {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            bail!("daemon started but did not answer within 5 seconds");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

async fn start(paths: &Paths, args: &DaemonRunArgs) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        start_launchd(paths, args)?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        hl_mux::server::start_detached_with_node(
            &paths.data.join("mux"),
            listen_options(args),
            node_options(args),
        )
        .await?;
    }
    wait_for_server(&paths.data.join("mux")).await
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
                listen_options(&args),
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
    }

    #[test]
    fn xml_escapes_all_plist_metacharacters() {
        assert_eq!(xml_escape("<&>\"'"), "&lt;&amp;&gt;&quot;&apos;");
    }
}

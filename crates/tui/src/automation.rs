use crate::headless::Permission;
use crate::paths::Paths;
use chrono::{DateTime, Utc};
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinSet;

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)] // CLI commands are constructed once while parsing.
pub enum AutomationCommand {
    #[command(about = "Create a recurring prompt automation")]
    Add {
        name: String,
        prompt: String,
        #[arg(
            long,
            value_name = "DURATION",
            help = "Run interval such as 30s, 15m, 2h, or 1d"
        )]
        every: String,
        #[arg(long)]
        cwd: Option<PathBuf>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        #[arg(long, value_enum, default_value_t = Permission::Auto)]
        permission: Permission,
        #[arg(long, help = "Maximum runtime for each turn in seconds")]
        timeout: Option<u64>,
        #[arg(long, help = "Run each prompt in a new Git worktree")]
        worktree: bool,
        #[arg(long, help = "Branch name for --worktree")]
        branch: Option<String>,
        #[arg(
            long,
            help = "Shell command that must exit 0 before each scheduled run"
        )]
        gate: Option<String>,
        #[arg(long, help = "Create the automation without enabling it")]
        disabled: bool,
    },
    #[command(visible_alias = "list", about = "List prompt automations")]
    Ls {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Remove prompt automations")]
    Remove { names: Vec<String> },
    #[command(about = "Enable prompt automations")]
    Enable { names: Vec<String> },
    #[command(about = "Disable prompt automations")]
    Disable { names: Vec<String> },
    #[command(about = "Run one automation immediately")]
    Run { name: String },
    #[command(about = "Print the latest automation run log")]
    Log {
        name: String,
        #[arg(long, default_value_t = 200, help = "Print only the last N lines")]
        lines: usize,
    },
    #[command(about = "Start the background automation scheduler")]
    Start,
    #[command(about = "Stop the background automation scheduler")]
    Stop,
    #[command(about = "Show automation scheduler status")]
    Status {
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Run the automation scheduler in the foreground")]
    Daemon,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Automation {
    pub prompt: String,
    pub every_seconds: u64,
    pub cwd: PathBuf,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_permission")]
    pub permission: String,
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub gate_script: Option<String>,
    #[serde(default)]
    pub last_gate_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_gate_status: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub last_started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_finished_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub last_success: Option<bool>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_session: Option<String>,
    #[serde(default)]
    pub last_log: Option<PathBuf>,
}

fn default_permission() -> String {
    "auto".into()
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct AutomationStore {
    #[serde(default)]
    automations: BTreeMap<String, Automation>,
}

impl AutomationStore {
    fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error.into()),
        };
        toml::from_str(&text).map_err(|error| eyre!("invalid automation store: {error}"))
    }

    fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self)?;
        let tmp = path.with_extension("toml.tmp");
        write_private(&tmp, text.as_bytes())?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AutomationRunKind {
    Manual,
    Scheduled,
}

impl AutomationRunKind {
    fn marker(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
        }
    }
}

fn active_marker(text: &str) -> Option<(u32, bool)> {
    let mut lines = text.lines();
    let pid = lines.next()?.trim().parse().ok()?;
    let manual = lines
        .next()
        .is_some_and(|kind| kind.trim() == AutomationRunKind::Manual.marker());
    Some((pid, !manual))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GateStatus {
    Passed,
    Skipped,
    TimedOut,
    Error,
}

impl GateStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed out",
            Self::Error => "error",
        }
    }
}

#[derive(Debug)]
struct RunOutcome {
    name: String,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    success: bool,
    error: Option<String>,
    session: Option<String>,
    log: PathBuf,
    overlapped: bool,
    gate_status: Option<GateStatus>,
    gate_finished_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct StatusJson<'a> {
    running: bool,
    pid: Option<u32>,
    automations: usize,
    enabled: usize,
    path: &'a Path,
}

pub async fn run(
    paths: Paths,
    command: AutomationCommand,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
) -> Result<()> {
    let paths = Paths {
        config: paths.config.canonicalize()?,
        data: paths.data.canonicalize()?,
    };
    match command {
        AutomationCommand::Add {
            name,
            prompt,
            every,
            cwd,
            account,
            model,
            effort,
            permission,
            timeout,
            worktree,
            branch,
            gate,
            disabled,
        } => {
            validate_name(&name)?;
            let prompt = if prompt == "-" {
                let mut input = String::new();
                std::io::stdin().read_to_string(&mut input)?;
                input
            } else {
                prompt
            };
            if prompt.trim().is_empty() {
                bail!("the automation prompt is empty");
            }
            if branch.is_some() && !worktree {
                bail!("--branch requires --worktree");
            }
            if gate.as_deref().is_some_and(|gate| gate.trim().is_empty()) {
                bail!("--gate must not be empty");
            }
            let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
            if !cwd.is_dir() {
                bail!("{} is not a folder", cwd.display());
            }
            let every_seconds = parse_duration_seconds(&every)?;
            if every_seconds == 0 {
                bail!("--every must be at least one second");
            }
            let path = automation_store_path(&paths);
            let _lock = StoreLock::acquire(&path)?;
            let mut store = AutomationStore::load(&path)?;
            if store.automations.contains_key(&name) {
                bail!("automation already exists: {name}");
            }
            store.automations.insert(
                name.clone(),
                Automation {
                    prompt,
                    every_seconds,
                    cwd,
                    account,
                    model,
                    effort,
                    permission: permission_name(permission).into(),
                    timeout_seconds: timeout,
                    worktree,
                    branch,
                    gate_script: gate,
                    last_gate_at: None,
                    last_gate_status: None,
                    enabled: !disabled,
                    runs: 0,
                    last_started_at: None,
                    last_finished_at: None,
                    last_success: None,
                    last_error: None,
                    last_session: None,
                    last_log: None,
                },
            );
            store.save(&path)?;
            println!("{name}");
        }
        AutomationCommand::Ls { json } => {
            let store = AutomationStore::load(&automation_store_path(&paths))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&store.automations)?);
            } else {
                println!("NAME\tENABLED\tEVERY\tRUNS\tLAST\tSTATUS\tGATE\tCWD");
                for (name, automation) in &store.automations {
                    println!(
                        "{}\t{}\t{}s\t{}\t{}\t{}\t{}\t{}",
                        name,
                        automation.enabled,
                        automation.every_seconds,
                        automation.runs,
                        automation
                            .last_finished_at
                            .map(|time| time.to_rfc3339())
                            .unwrap_or_else(|| "-".into()),
                        match (automation.last_success, &automation.last_error) {
                            (Some(true), _) => "ok".into(),
                            (Some(false), Some(error)) => format!("error: {error}"),
                            (Some(false), None) => "error".into(),
                            (None, _) => "never run".into(),
                        },
                        match (&automation.last_gate_status, automation.last_gate_at) {
                            (Some(status), Some(at)) => format!("{status} {}", at.to_rfc3339()),
                            (Some(status), None) => status.clone(),
                            (None, _) => "-".into(),
                        },
                        automation.cwd.display()
                    );
                }
            }
        }
        AutomationCommand::Remove { names } => {
            let path = automation_store_path(&paths);
            let _lock = StoreLock::acquire(&path)?;
            let mut store = AutomationStore::load(&path)?;
            for name in names {
                if store.automations.remove(&name).is_none() {
                    bail!("automation not found: {name}");
                }
            }
            store.save(&path)?;
        }
        AutomationCommand::Enable { names } => {
            set_enabled(&paths, &names, true)?;
        }
        AutomationCommand::Disable { names } => {
            set_enabled(&paths, &names, false)?;
        }
        AutomationCommand::Run { name } => {
            let path = automation_store_path(&paths);
            let store = AutomationStore::load(&path)?;
            let automation = store
                .automations
                .get(&name)
                .cloned()
                .ok_or_else(|| eyre!("automation not found: {name}"))?;
            let outcome = execute_automation(
                &paths,
                name,
                automation,
                engine,
                explicit_config,
                explicit_data,
                AutomationRunKind::Manual,
            )
            .await;
            if !outcome.overlapped {
                record_outcome(&path, &outcome)?;
            }
            if !outcome.success {
                bail!(
                    "automation failed: {}",
                    outcome.error.unwrap_or_else(|| "unknown error".into())
                );
            }
        }
        AutomationCommand::Log { name, lines } => {
            let store = AutomationStore::load(&automation_store_path(&paths))?;
            let automation = store
                .automations
                .get(&name)
                .ok_or_else(|| eyre!("automation not found: {name}"))?;
            let path = automation
                .last_log
                .as_ref()
                .ok_or_else(|| eyre!("automation has no run log yet: {name}"))?;
            let bytes = std::fs::read(path)
                .map_err(|error| eyre!("could not read {}: {error}", path.display()))?;
            let text = String::from_utf8_lossy(&bytes);
            let mut lines_iter = text.lines().collect::<Vec<_>>();
            if lines == 0 {
                lines_iter.clear();
            } else if lines_iter.len() > lines {
                lines_iter.drain(..lines_iter.len() - lines);
            }
            if !lines_iter.is_empty() {
                use std::io::Write as _;
                let mut out = std::io::stdout().lock();
                for line in lines_iter {
                    out.write_all(line.as_bytes())?;
                    out.write_all(b"\n")?;
                }
            }
        }
        AutomationCommand::Start => start_daemon(&paths, engine, explicit_config, explicit_data)?,
        AutomationCommand::Stop => stop_daemon(&paths)?,
        AutomationCommand::Status { json } => print_status(&paths, json)?,
        AutomationCommand::Daemon => daemon(&paths, engine, explicit_config, explicit_data).await?,
    }
    Ok(())
}

fn automation_store_path(paths: &Paths) -> PathBuf {
    paths.data.join("automations.toml")
}

fn pid_path(paths: &Paths) -> PathBuf {
    paths.data.join("automation-daemon.pid")
}

fn daemon_log_path(paths: &Paths) -> PathBuf {
    paths.data.join("automation-daemon.log")
}

fn automation_log_dir(paths: &Paths) -> PathBuf {
    paths.data.join("automation-logs")
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(true).write(true).mode(0o600);
        std::io::Write::write_all(&mut options.open(path)?, bytes)?;
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    std::fs::write(path, bytes)?;
    Ok(())
}

struct StoreLock(PathBuf);

impl StoreLock {
    fn acquire(store_path: &Path) -> Result<Self> {
        let path = store_path.with_extension("lock");
        for _ in 0..100 {
            let mut options = std::fs::OpenOptions::new();
            match options.create_new(true).write(true).open(&path) {
                Ok(mut file) => {
                    use std::io::Write as _;
                    let _ = writeln!(file, "{}", std::process::id());
                    return Ok(Self(path));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let stale = std::fs::metadata(&path)
                        .and_then(|metadata| metadata.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(30));
                    if stale {
                        let _ = std::fs::remove_file(&path);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(error.into()),
            }
        }
        bail!("timed out waiting for the automation store lock")
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct ActiveRun(PathBuf);

impl ActiveRun {
    fn acquire(paths: &Paths, name: &str, kind: AutomationRunKind) -> Option<Self> {
        let path = paths
            .data
            .join("automation-active")
            .join(format!("{name}.pid"));
        std::fs::create_dir_all(path.parent()?).ok()?;
        for _ in 0..2 {
            let mut options = std::fs::OpenOptions::new();
            match options.create_new(true).write(true).open(&path) {
                Ok(mut file) => {
                    use std::io::Write as _;
                    writeln!(file, "{}\n{}", std::process::id(), kind.marker()).ok()?;
                    return Some(Self(path));
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let live = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| active_marker(&text))
                        .is_some_and(|(pid, _)| pid_alive(pid));
                    if live {
                        return None;
                    }
                    let _ = std::fs::remove_file(&path);
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl ActiveRun {
    fn update_pid(&self, pid: u32, kind: AutomationRunKind) {
        let _ = write_private(&self.0, format!("{pid}\n{}\n", kind.marker()).as_bytes());
    }
}

impl Drop for ActiveRun {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn validate_name(name: &str) -> Result<()> {
    if !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Ok(());
    }
    bail!("automation names may contain only ASCII letters, digits, '.', '_' and '-'")
}

fn permission_name(permission: Permission) -> &'static str {
    match permission {
        Permission::Auto => "auto",
        Permission::ReadOnly => "read-only",
        Permission::FullAccess => "full-access",
    }
}

pub fn parse_duration_seconds(value: &str) -> Result<u64> {
    let (number, scale) = if let Some(value) = value.strip_suffix("ms") {
        (value, 0.001)
    } else if let Some(value) = value.strip_suffix('s') {
        (value, 1.0)
    } else if let Some(value) = value.strip_suffix('m') {
        (value, 60.0)
    } else if let Some(value) = value.strip_suffix('h') {
        (value, 3_600.0)
    } else if let Some(value) = value.strip_suffix('d') {
        (value, 86_400.0)
    } else {
        (value, 1.0)
    };
    let seconds = number.parse::<f64>()? * scale;
    if !seconds.is_finite() || seconds < 0.0 {
        bail!("invalid duration: {value}");
    }
    Ok(seconds.ceil() as u64)
}

fn set_enabled(paths: &Paths, names: &[String], enabled: bool) -> Result<()> {
    let path = automation_store_path(paths);
    let _lock = StoreLock::acquire(&path)?;
    let mut store = AutomationStore::load(&path)?;
    for name in names {
        let automation = store
            .automations
            .get_mut(name)
            .ok_or_else(|| eyre!("automation not found: {name}"))?;
        automation.enabled = enabled;
    }
    store.save(&path)
}

fn custom_path_args(
    paths: &Paths,
    explicit_config: bool,
    explicit_data: bool,
) -> Vec<(&'static str, PathBuf)> {
    let mut args = Vec::new();
    if explicit_config {
        args.push(("--config-dir", paths.config.clone()));
    }
    if explicit_data {
        args.push(("--data-dir", paths.data.clone()));
    }
    args
}

fn start_daemon(
    paths: &Paths,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
) -> Result<()> {
    if let Some(pid) = read_pid(paths)
        && pid_alive(pid)
    {
        bail!("automation scheduler is already running with pid {pid}");
    }
    std::fs::create_dir_all(&paths.data)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(daemon_log_path(paths))?;
    let err = log.try_clone()?;
    let exe = std::env::current_exe()?;
    let mut command = std::process::Command::new(exe);
    command.arg("--engine").arg(engine);
    for (flag, path) in custom_path_args(paths, explicit_config, explicit_data) {
        command.arg(flag).arg(path);
    }
    command
        .arg("automation")
        .arg("daemon")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(log))
        .stderr(std::process::Stdio::from(err));
    let child = command.spawn()?;
    println!("started automation scheduler pid {}", child.id());
    Ok(())
}

fn read_pid(paths: &Paths) -> Option<u32> {
    std::fs::read_to_string(pid_path(paths))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(windows)]
    {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output();
        output
            .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

fn kill_process_tree(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        if rustix::process::kill_process_group(pid, rustix::process::Signal::KILL).is_ok() {
            return true;
        }
        rustix::process::kill_process(pid, rustix::process::Signal::KILL).is_ok()
    }
    #[cfg(windows)]
    {
        stop_process_tree(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

fn stop_process_tree(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        if rustix::process::kill_process_group(pid, rustix::process::Signal::TERM).is_ok() {
            return true;
        }
        rustix::process::kill_process(pid, rustix::process::Signal::TERM).is_ok()
    }
    #[cfg(windows)]
    {
        std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

fn active_scheduled_pids(paths: &Paths) -> Vec<u32> {
    let daemon_pid = read_pid(paths);
    let active = paths.data.join("automation-active");
    let Ok(entries) = std::fs::read_dir(active) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            std::fs::read_to_string(entry.path())
                .ok()
                .and_then(|text| active_marker(&text))
        })
        .filter_map(|(pid, scheduled)| (scheduled && Some(pid) != daemon_pid).then_some(pid))
        .collect()
}

fn stop_active_runs(paths: &Paths) {
    for pid in active_scheduled_pids(paths) {
        let _ = stop_process_tree(pid);
    }
}

fn kill_active_runs(paths: &Paths) {
    for pid in active_scheduled_pids(paths) {
        let _ = kill_process_tree(pid);
    }
}

async fn shutdown_signal() -> &'static str {
    #[cfg(unix)]
    {
        let terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate());
        if let Ok(mut terminate) = terminate {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => "interrupt",
                _ = terminate.recv() => "terminate",
            }
        } else {
            let _ = tokio::signal::ctrl_c().await;
            "interrupt"
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        "interrupt"
    }
}

async fn join_shutdown_tasks(tasks: &mut JoinSet<RunOutcome>) {
    while let Some(joined) = tasks.join_next().await {
        if let Err(error) = joined {
            eprintln!("automation task failed while stopping: {error}");
        }
    }
}

async fn shutdown_active_runs(paths: &Paths, tasks: &mut JoinSet<RunOutcome>) {
    stop_active_runs(paths);
    let graceful = tokio::time::timeout(Duration::from_secs(2), join_shutdown_tasks(tasks)).await;
    if graceful.is_err() {
        kill_active_runs(paths);
        let _ = tokio::time::timeout(Duration::from_secs(1), join_shutdown_tasks(tasks)).await;
        tasks.abort_all();
    }
}

fn stop_daemon(paths: &Paths) -> Result<()> {
    let Some(pid) = read_pid(paths) else {
        bail!("automation scheduler is not running");
    };
    stop_active_runs(paths);
    let stopped = stop_process_tree(pid);
    if stopped {
        let _ = std::fs::remove_file(pid_path(paths));
        println!("stopped automation scheduler pid {pid}");
        Ok(())
    } else {
        bail!("could not stop automation scheduler pid {pid}");
    }
}

fn print_status(paths: &Paths, json: bool) -> Result<()> {
    let pid = read_pid(paths).filter(|pid| pid_alive(*pid));
    let store = AutomationStore::load(&automation_store_path(paths))?;
    let enabled = store
        .automations
        .values()
        .filter(|item| item.enabled)
        .count();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&StatusJson {
                running: pid.is_some(),
                pid,
                automations: store.automations.len(),
                enabled,
                path: &automation_store_path(paths),
            })?
        );
    } else {
        println!(
            "running={} pid={} automations={} enabled={}",
            pid.is_some(),
            pid.map(|pid| pid.to_string()).unwrap_or_else(|| "-".into()),
            store.automations.len(),
            enabled
        );
    }
    Ok(())
}

async fn daemon(
    paths: &Paths,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
) -> Result<()> {
    if let Some(pid) = read_pid(paths)
        && pid != std::process::id()
        && pid_alive(pid)
    {
        bail!("automation scheduler is already running with pid {pid}");
    }
    std::fs::write(pid_path(paths), format!("{}\n", std::process::id()))?;
    std::fs::create_dir_all(automation_log_dir(paths))?;
    let mut tasks: JoinSet<RunOutcome> = JoinSet::new();
    let mut active = HashSet::new();
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        while let Some(joined) = tasks.try_join_next() {
            match joined {
                Ok(outcome) => {
                    active.remove(&outcome.name);
                    if !outcome.overlapped
                        && let Err(error) = record_outcome(&automation_store_path(paths), &outcome)
                    {
                        eprintln!("could not record automation {}: {error}", outcome.name);
                    }
                }
                Err(error) => eprintln!("automation task failed: {error}"),
            }
        }

        let now = Utc::now();
        let store = match AutomationStore::load(&automation_store_path(paths)) {
            Ok(store) => store,
            Err(error) => {
                eprintln!("could not load automations: {error}");
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        for (name, automation) in store.automations {
            if !automation.enabled || active.contains(&name) || !due(&automation, now) {
                continue;
            }
            active.insert(name.clone());
            let paths = paths.clone();
            let engine = engine.to_owned();
            tasks.spawn(async move {
                execute_automation(
                    &paths,
                    name,
                    automation,
                    &engine,
                    explicit_config,
                    explicit_data,
                    AutomationRunKind::Scheduled,
                )
                .await
            });
        }
        tokio::select! {
            signal = &mut shutdown => {
                eprintln!("stopping automation scheduler after {signal}");
                shutdown_active_runs(paths, &mut tasks).await;
                let _ = std::fs::remove_file(pid_path(paths));
                return Ok(());
            }
            _ = tokio::time::sleep(Duration::from_secs(2)) => {}
        }
    }
}

fn due(automation: &Automation, now: DateTime<Utc>) -> bool {
    let gate_waits = automation
        .last_gate_status
        .as_deref()
        .is_some_and(|status| status != GateStatus::Passed.as_str());
    let last = match (automation.last_started_at, automation.last_gate_at) {
        (Some(run), Some(gate)) if gate_waits => Some(run.max(gate)),
        (Some(run), _) => Some(run),
        (None, gate) => gate,
    };
    let Some(last) = last else {
        return true;
    };
    (now - last).num_seconds() >= automation.every_seconds as i64
}

fn automation_branch_name(branch: Option<&str>, started_at: DateTime<Utc>) -> String {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "{}-{}-{}",
        branch.unwrap_or("hl-automation"),
        started_at.format("%Y%m%dT%H%M%SZ"),
        &unique[..8]
    )
}

const GATE_TIMEOUT: Duration = Duration::from_secs(60);
const GATE_OUTPUT_BYTES: usize = 4096;

enum GateResult {
    Passed,
    Skipped(String),
    TimedOut,
    Error(String),
}

impl GateResult {
    fn status(&self) -> GateStatus {
        match self {
            Self::Passed => GateStatus::Passed,
            Self::Skipped(_) => GateStatus::Skipped,
            Self::TimedOut => GateStatus::TimedOut,
            Self::Error(_) => GateStatus::Error,
        }
    }
}

async fn read_limited(mut pipe: impl tokio::io::AsyncRead + Unpin, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(count) => {
                let keep = limit.saturating_sub(out.len()).min(count);
                out.extend_from_slice(&chunk[..keep]);
            }
        }
    }
    out
}

async fn collect_gate_output(
    task: Option<tokio::task::JoinHandle<Vec<u8>>>,
    grace: Duration,
) -> String {
    let Some(mut task) = task else {
        return String::new();
    };
    match tokio::time::timeout(grace, &mut task).await {
        Ok(Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(Err(_)) => String::new(),
        Err(_) => {
            task.abort();
            String::new()
        }
    }
}

async fn run_gate(
    script: &str,
    cwd: &Path,
    active: Option<&ActiveRun>,
    kind: AutomationRunKind,
) -> GateResult {
    run_gate_with_timeout(script, cwd, active, kind, GATE_TIMEOUT).await
}

async fn run_gate_with_timeout(
    script: &str,
    cwd: &Path,
    active: Option<&ActiveRun>,
    kind: AutomationRunKind,
    gate_timeout: Duration,
) -> GateResult {
    let mut command = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "/bin/sh" });
    #[cfg(windows)]
    {
        command.args(["/d", "/s", "/c"]);
        // cmd /s strips one outer pair of quotes before executing the remainder
        // verbatim. Supply that pair so user scripts may themselves start with
        // a quoted executable or path.
        command.raw_arg(format!("\"{script}\""));
    }
    #[cfg(not(windows))]
    command.args(["-c", script]);
    #[cfg(unix)]
    command.process_group(0);
    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return GateResult::Error(format!("could not start gate command: {error}")),
    };
    if let (Some(active), Some(pid)) = (active, child.id()) {
        active.update_pid(pid, kind);
    }
    let stdout = child
        .stdout
        .take()
        .map(|pipe| tokio::spawn(read_limited(pipe, GATE_OUTPUT_BYTES / 2)));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| tokio::spawn(read_limited(pipe, GATE_OUTPUT_BYTES / 2)));
    let started = tokio::time::Instant::now();
    let waited = tokio::time::timeout(gate_timeout, child.wait()).await;
    if waited.is_err() {
        if let Some(pid) = child.id() {
            kill_process_tree(pid);
        } else {
            let _ = child.start_kill();
        }
        let _ = child.wait().await;
    }
    let grace = if waited.is_err() {
        Duration::ZERO
    } else {
        gate_timeout
            .saturating_sub(started.elapsed())
            .min(Duration::from_millis(250))
    };
    let stdout = collect_gate_output(stdout, grace).await;
    let stderr = collect_gate_output(stderr, grace).await;
    let output = [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    match waited {
        Err(_) => GateResult::TimedOut,
        Ok(Err(error)) => GateResult::Error(format!("could not run gate command: {error}")),
        Ok(Ok(status)) if status.success() => GateResult::Passed,
        Ok(Ok(status)) => {
            let detail = if output.is_empty() {
                format!("gate command exited with {status}")
            } else {
                format!("gate command exited with {status}\n{output}")
            };
            GateResult::Skipped(detail)
        }
    }
}

async fn execute_automation(
    paths: &Paths,
    name: String,
    automation: Automation,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
    kind: AutomationRunKind,
) -> RunOutcome {
    let started_at = Utc::now();
    let finished_at = started_at;
    let log_dir = automation_log_dir(paths);
    let _ = std::fs::create_dir_all(&log_dir);
    let active = ActiveRun::acquire(paths, &name, kind);
    if active.is_none() {
        let log = log_dir.join(format!(
            "{}-{}-overlap.jsonl",
            name,
            started_at.format("%Y%m%dT%H%M%SZ")
        ));
        let _ = write_private(
            &log,
            b"automation is already running
",
        );
        return RunOutcome {
            name,
            started_at,
            finished_at,
            success: false,
            error: Some("automation is already running".into()),
            session: None,
            log,
            overlapped: true,
            gate_status: None,
            gate_finished_at: None,
        };
    }
    let mut gate_status = None;
    let mut gate_finished_at = None;
    if kind == AutomationRunKind::Scheduled
        && let Some(script) = automation
            .gate_script
            .as_deref()
            .filter(|script| !script.trim().is_empty())
    {
        let gate = run_gate(script, &automation.cwd, active.as_ref(), kind).await;
        gate_finished_at = Some(Utc::now());
        gate_status = Some(gate.status());
        if !matches!(gate, GateResult::Passed) {
            let finished_at = Utc::now();
            let stamp = started_at.format("%Y%m%dT%H%M%SZ");
            let log = log_dir.join(format!("{name}-{stamp}-gate.jsonl"));
            let (success, error, detail) = match &gate {
                GateResult::Passed => unreachable!(),
                GateResult::Skipped(detail) => (true, None, detail.clone()),
                GateResult::TimedOut => (
                    false,
                    Some("gate command timed out after 60 seconds".into()),
                    "gate command timed out after 60 seconds".into(),
                ),
                GateResult::Error(detail) => (false, Some(detail.clone()), detail.clone()),
            };
            let contents = format!("automation run did not start: {detail}\n");
            if let Err(write_error) = write_private(&log, contents.as_bytes()) {
                eprintln!(
                    "could not write automation log {}: {write_error}",
                    log.display()
                );
            }
            return RunOutcome {
                name,
                started_at,
                finished_at,
                success,
                error,
                session: None,
                log,
                overlapped: false,
                gate_status,
                gate_finished_at,
            };
        }
    }
    let mut command = tokio::process::Command::new(
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hyperlattice")),
    );
    command.arg("--engine").arg(engine);
    for (flag, path) in custom_path_args(paths, explicit_config, explicit_data) {
        command.arg(flag).arg(path);
    }
    command
        .arg("exec")
        .arg("-")
        .arg("--cwd")
        .arg(&automation.cwd)
        .arg("--permission")
        .arg(&automation.permission)
        .arg("--json");
    if let Some(account) = &automation.account {
        command.arg("--account").arg(account);
    }
    if let Some(model) = &automation.model {
        command.arg("--model").arg(model);
    }
    if let Some(effort) = &automation.effort {
        command.arg("--effort").arg(effort);
    }
    if let Some(timeout) = automation.timeout_seconds {
        command.arg("--timeout").arg(timeout.to_string());
    }
    if automation.worktree {
        command.arg("--worktree");
    }
    if automation.worktree {
        command.arg("--branch").arg(automation_branch_name(
            automation.branch.as_deref(),
            started_at,
        ));
    }
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    if kind == AutomationRunKind::Scheduled {
        command.process_group(0);
    }
    let output = match command.spawn() {
        Ok(mut child) => {
            if let Some(pid) = child.id()
                && let Some(active) = &active
            {
                active.update_pid(pid, kind);
            }
            let prompt = automation.prompt.clone();
            if let Some(mut stdin) = child.stdin.take() {
                tokio::spawn(async move {
                    let _ = stdin.write_all(prompt.as_bytes()).await;
                });
            }
            child.wait_with_output().await
        }
        Err(error) => Err(error),
    };
    let finished_at = Utc::now();
    let stamp = started_at.format("%Y%m%dT%H%M%SZ");
    let log_dir = automation_log_dir(paths);
    if let Err(error) = std::fs::create_dir_all(&log_dir) {
        eprintln!(
            "could not create automation log directory {}: {error}",
            log_dir.display()
        );
    }
    let log = log_dir.join(format!("{name}-{stamp}.jsonl"));
    let (success, error, session, contents) = match output {
        Ok(output) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            let result = parse_exec_result(&stdout);
            let success =
                output.status.success() && result.as_ref().is_none_or(|result| result.success);
            let error = if success {
                None
            } else {
                result
                    .as_ref()
                    .and_then(|result| result.error.clone())
                    .or_else(|| {
                        (!stderr.trim().is_empty())
                            .then(|| stderr.trim().chars().take(500).collect())
                    })
                    .or_else(|| Some(format!("exec exited with {}", output.status)))
            };
            let session = result.and_then(|result| result.session);
            let mut contents = stdout;
            if !stderr.trim().is_empty() {
                contents.push_str("\n[stderr]\n");
                contents.push_str(&stderr);
            }
            (success, error, session, contents)
        }
        Err(error) => (
            false,
            Some(format!("could not start hyperlattice exec: {error}")),
            None,
            String::new(),
        ),
    };
    if let Err(write_error) = write_private(&log, contents.as_bytes()) {
        eprintln!(
            "could not write automation log {}: {write_error}",
            log.display()
        );
    }
    RunOutcome {
        name,
        started_at,
        finished_at,
        success,
        error,
        session,
        log,
        overlapped: false,
        gate_status,
        gate_finished_at,
    }
}

#[derive(Deserialize)]
struct ExecResultLine {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    success: bool,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    session: Option<String>,
}

fn parse_exec_result(stdout: &str) -> Option<ExecResultLine> {
    stdout
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<ExecResultLine>(line).ok())
        .find(|line| line.kind == "result")
}

fn record_outcome(path: &Path, outcome: &RunOutcome) -> Result<()> {
    let _lock = StoreLock::acquire(path)?;
    let mut store = AutomationStore::load(path)?;
    let Some(automation) = store.automations.get_mut(&outcome.name) else {
        return Ok(());
    };
    if let Some(status) = outcome.gate_status {
        automation.last_gate_at = Some(outcome.gate_finished_at.unwrap_or(outcome.finished_at));
        automation.last_gate_status = Some(status.as_str().into());
        automation.last_log = Some(outcome.log.clone());
        if status != GateStatus::Passed {
            store.save(path)?;
            return Ok(());
        }
    }
    automation.runs += 1;
    automation.last_started_at = Some(outcome.started_at);
    automation.last_finished_at = Some(outcome.finished_at);
    automation.last_success = Some(outcome.success);
    automation.last_error = outcome.error.clone();
    automation.last_session = outcome.session.clone();
    automation.last_log = Some(outcome.log.clone());
    store.save(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_suffixed_and_bare_seconds() {
        assert_eq!(parse_duration_seconds("500ms").unwrap(), 1);
        assert_eq!(parse_duration_seconds("30s").unwrap(), 30);
        assert_eq!(parse_duration_seconds("15m").unwrap(), 900);
        assert_eq!(parse_duration_seconds("2h").unwrap(), 7_200);
        assert_eq!(parse_duration_seconds("1d").unwrap(), 86_400);
        assert_eq!(parse_duration_seconds("3").unwrap(), 3);
    }

    #[test]
    fn automation_store_roundtrips() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        let mut store = AutomationStore::default();
        store.automations.insert(
            "nightly".into(),
            Automation {
                prompt: "check the repository".into(),
                every_seconds: 3_600,
                cwd: PathBuf::from("/tmp"),
                account: None,
                model: Some("auto".into()),
                effort: None,
                permission: "auto".into(),
                timeout_seconds: Some(60),
                worktree: true,
                branch: Some("automation".into()),
                gate_script: Some("test -f ready".into()),
                last_gate_at: None,
                last_gate_status: None,
                enabled: true,
                runs: 0,
                last_started_at: None,
                last_finished_at: None,
                last_success: None,
                last_error: None,
                last_session: None,
                last_log: None,
            },
        );
        store.save(&path).unwrap();
        let loaded = AutomationStore::load(&path).unwrap();
        assert_eq!(loaded.automations["nightly"].prompt, "check the repository");
        assert!(loaded.automations["nightly"].worktree);
        assert_eq!(
            loaded.automations["nightly"].gate_script.as_deref(),
            Some("test -f ready")
        );
    }
    #[test]
    fn unreadable_automation_store_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        std::fs::create_dir(&path).unwrap();
        assert!(AutomationStore::load(&path).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gate_commands_pass_or_skip_in_the_working_directory() {
        let temp = tempfile::tempdir().unwrap();
        assert!(matches!(
            run_gate("test -d .", temp.path(), None, AutomationRunKind::Scheduled).await,
            GateResult::Passed
        ));
        let skipped = run_gate(
            "echo not-ready >&2; exit 7",
            temp.path(),
            None,
            AutomationRunKind::Scheduled,
        )
        .await;
        let GateResult::Skipped(detail) = skipped else {
            panic!("expected a skipped gate");
        };
        assert!(detail.contains("exit status: 7"));
        assert!(detail.contains("not-ready"));

        assert!(matches!(
            run_gate(
                "seq 1 20000",
                temp.path(),
                None,
                AutomationRunKind::Scheduled
            )
            .await,
            GateResult::Passed
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gate_output_collection_is_bounded_when_a_child_inherits_pipes() {
        let temp = tempfile::tempdir().unwrap();
        let started = tokio::time::Instant::now();
        let result = run_gate_with_timeout(
            "sleep 4 &",
            temp.path(),
            None,
            AutomationRunKind::Scheduled,
            Duration::from_secs(2),
        )
        .await;
        assert!(matches!(result, GateResult::Passed));
        assert!(started.elapsed() < Duration::from_millis(1500));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_gate_timeout_kills_the_process_tree() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("survived");
        let script = format!("(sleep 1; echo survived > '{}') & wait", marker.display());
        let started = tokio::time::Instant::now();
        let result = run_gate_with_timeout(
            &script,
            temp.path(),
            None,
            AutomationRunKind::Scheduled,
            Duration::from_millis(50),
        )
        .await;
        assert!(matches!(result, GateResult::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(1));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(!marker.exists());
    }

    #[test]
    fn a_passed_gate_records_the_gate_completion_time() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let paths = Paths {
            config: config.canonicalize().unwrap(),
            data: data.canonicalize().unwrap(),
        };
        let store_path = automation_store_path(&paths);
        let automation = Automation {
            prompt: "do work".into(),
            every_seconds: 60,
            cwd: temp.path().canonicalize().unwrap(),
            account: None,
            model: None,
            effort: None,
            permission: "auto".into(),
            timeout_seconds: None,
            worktree: false,
            branch: None,
            gate_script: Some("exit 0".into()),
            last_gate_at: None,
            last_gate_status: None,
            enabled: true,
            runs: 0,
            last_started_at: None,
            last_finished_at: None,
            last_success: None,
            last_error: None,
            last_session: None,
            last_log: None,
        };
        let mut initial = AutomationStore::default();
        initial.automations.insert("gated".into(), automation);
        initial.save(&store_path).unwrap();
        let started_at = Utc::now();
        let gate_finished_at = started_at + chrono::Duration::seconds(1);
        let finished_at = started_at + chrono::Duration::seconds(10);
        let outcome = RunOutcome {
            name: "gated".into(),
            started_at,
            finished_at,
            success: true,
            error: None,
            session: None,
            log: temp.path().join("run.jsonl"),
            overlapped: false,
            gate_status: Some(GateStatus::Passed),
            gate_finished_at: Some(gate_finished_at),
        };
        record_outcome(&store_path, &outcome).unwrap();
        let store = AutomationStore::load(&store_path).unwrap();
        let stored = &store.automations["gated"];
        assert_eq!(stored.last_gate_at, Some(gate_finished_at));
        assert_eq!(stored.last_started_at, Some(started_at));
        assert_eq!(stored.last_finished_at, Some(finished_at));

        let mut due_check = stored.clone();
        due_check.every_seconds = 8;
        due_check.last_started_at = Some(started_at);
        due_check.last_gate_at = Some(started_at + chrono::Duration::seconds(5));
        let now = started_at + chrono::Duration::seconds(10);
        due_check.last_gate_status = Some("passed".into());
        assert!(due(&due_check, now));
        due_check.last_gate_status = Some("skipped".into());
        assert!(!due(&due_check, now));
    }

    #[tokio::test]
    async fn a_skipped_gate_records_the_check_without_starting_a_run() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let paths = Paths {
            config: config.canonicalize().unwrap(),
            data: data.canonicalize().unwrap(),
        };
        let store_path = automation_store_path(&paths);
        let automation = Automation {
            prompt: "do work".into(),
            every_seconds: 60,
            cwd: temp.path().canonicalize().unwrap(),
            account: None,
            model: None,
            effort: None,
            permission: "auto".into(),
            timeout_seconds: None,
            worktree: false,
            branch: None,
            gate_script: Some("exit 3".into()),
            last_gate_at: None,
            last_gate_status: None,
            enabled: true,
            runs: 0,
            last_started_at: None,
            last_finished_at: None,
            last_success: None,
            last_error: None,
            last_session: None,
            last_log: None,
        };
        let mut initial = AutomationStore::default();
        initial
            .automations
            .insert("gated".into(), automation.clone());
        initial.save(&store_path).unwrap();
        let outcome = execute_automation(
            &paths,
            "gated".into(),
            automation,
            "fake",
            false,
            false,
            AutomationRunKind::Scheduled,
        )
        .await;
        assert!(outcome.success);
        assert_eq!(outcome.gate_status, Some(GateStatus::Skipped));
        assert!(outcome.session.is_none());
        record_outcome(&store_path, &outcome).unwrap();
        let store = AutomationStore::load(&store_path).unwrap();
        let stored = store.automations["gated"].clone();
        assert_eq!(stored.runs, 0);
        assert_eq!(stored.last_gate_status.as_deref(), Some("skipped"));
        assert!(stored.last_gate_at.is_some());
        assert!(stored.last_started_at.is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_kills_active_process_groups_that_ignore_term() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let data = temp.path().join("data");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let paths = Paths {
            config: config.canonicalize().unwrap(),
            data: data.canonicalize().unwrap(),
        };
        let active_dir = paths.data.join("automation-active");
        std::fs::create_dir_all(&active_dir).unwrap();
        let ready = temp.path().join("ready");
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args([
                "-c",
                &format!(
                    "trap '' TERM; (trap '' TERM; exec sleep 30) & echo ready > '{}'; wait",
                    ready.display()
                ),
            ])
            .process_group(0);
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        for _ in 0..100 {
            if ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(ready.exists());
        write_private(
            &active_dir.join("gated.pid"),
            format!("{pid}\nscheduled\n").as_bytes(),
        )
        .unwrap();
        let mut tasks: JoinSet<RunOutcome> = JoinSet::new();
        tasks.spawn(async move {
            let _ = child.wait().await;
            let now = Utc::now();
            RunOutcome {
                name: "gated".into(),
                started_at: now,
                finished_at: now,
                success: false,
                error: None,
                session: None,
                log: PathBuf::from("shutdown.jsonl"),
                overlapped: false,
                gate_status: None,
                gate_finished_at: None,
            }
        });

        let started = tokio::time::Instant::now();
        shutdown_active_runs(&paths, &mut tasks).await;

        assert!(tasks.is_empty());
        assert!(!pid_alive(pid));
        assert!(started.elapsed() >= Duration::from_millis(1500));
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn automation_branch_names_are_unique() {
        let started_at = Utc::now();
        let first = automation_branch_name(Some("automation"), started_at);
        let second = automation_branch_name(Some("automation"), started_at);
        assert_ne!(first, second);
        assert!(first.starts_with("automation-"));
        assert!(automation_branch_name(None, started_at).starts_with("hl-automation-"));
    }

    #[test]
    fn custom_path_args_follow_rather_than_compare_overrides() {
        let paths = Paths {
            config: PathBuf::from("/tmp/default-config"),
            data: PathBuf::from("/tmp/default-data"),
        };
        assert_eq!(
            custom_path_args(&paths, true, true),
            vec![
                ("--config-dir", paths.config.clone()),
                ("--data-dir", paths.data.clone())
            ]
        );
        assert_eq!(
            custom_path_args(&paths, true, false),
            vec![("--config-dir", paths.config.clone())]
        );
        assert!(custom_path_args(&paths, false, false).is_empty());
    }

    #[test]
    fn active_markers_distinguish_manual_and_legacy_runs() {
        assert_eq!(active_marker("123\nmanual\n"), Some((123, false)));
        assert_eq!(active_marker("123\nscheduled\n"), Some((123, true)));
        assert_eq!(active_marker("123\n"), Some((123, true)));
    }
}

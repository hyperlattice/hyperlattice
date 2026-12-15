use crate::headless::Permission;
use crate::paths::Paths;
use chrono::{DateTime, Utc};
use clap::{Subcommand, ValueEnum};
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt as _;
use tokio::task::JoinSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum AutomationSessionMode {
    #[default]
    Fresh,
    Continue,
}

impl AutomationSessionMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Continue => "continue",
        }
    }
}

#[derive(Debug, Subcommand)]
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
            value_name = "SCRIPT",
            help = "Run each scheduled prompt only when this shell script exits 0"
        )]
        gate: Option<Box<String>>,
        #[arg(
            long,
            value_enum,
            default_value = "fresh",
            help = "Start a fresh session each run or continue the previous automation session"
        )]
        session_mode: AutomationSessionMode,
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    pub gate: Option<String>,
    #[serde(default)]
    pub session_mode: AutomationSessionMode,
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
    pub last_skipped: bool,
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

#[derive(Debug)]
struct RunOutcome {
    name: String,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    success: bool,
    skipped: bool,
    error: Option<String>,
    session: Option<String>,
    log: PathBuf,
    overlapped: bool,
    abandoned: bool,
}

#[derive(Serialize)]
struct StatusJson<'a> {
    running: bool,
    pid: Option<u32>,
    automations: usize,
    enabled: usize,
    path: &'a Path,
}

#[derive(Serialize, Deserialize)]
struct DaemonCapabilities {
    pid: u32,
    gates: bool,
    #[serde(default)]
    session_modes: bool,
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
            session_mode,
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
            let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
            if !cwd.is_dir() {
                bail!("{} is not a folder", cwd.display());
            }
            let every_seconds = parse_duration_seconds(&every)?;
            if every_seconds == 0 {
                bail!("--every must be at least one second");
            }
            let gate = match gate {
                Some(gate) if gate.trim().is_empty() => bail!("--gate cannot be empty"),
                Some(gate) => {
                    let gate = gate.trim();
                    #[cfg(windows)]
                    if gate.contains(['\r', '\n']) {
                        bail!("--gate cannot contain newlines on Windows");
                    }
                    Some(gate.to_owned())
                }
                None => None,
            };
            if gate.is_some() && !running_scheduler_supports_gates(&paths) {
                bail!("restart the automation scheduler before adding a gated automation");
            }
            if session_mode == AutomationSessionMode::Continue
                && !running_scheduler_supports_session_modes(&paths)
            {
                bail!("restart the automation scheduler before adding a continuing automation");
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
                    gate,
                    session_mode,
                    enabled: !disabled,
                    runs: 0,
                    last_started_at: None,
                    last_finished_at: None,
                    last_success: None,
                    last_skipped: false,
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
                println!("NAME\tENABLED\tEVERY\tSESSION\tRUNS\tLAST\tSTATUS\tCWD");
                for (name, automation) in &store.automations {
                    println!(
                        "{}\t{}\t{}s\t{}\t{}\t{}\t{}\t{}",
                        name,
                        automation.enabled,
                        automation.every_seconds,
                        automation.session_mode.as_str(),
                        automation.runs,
                        automation
                            .last_finished_at
                            .map(|time| time.to_rfc3339())
                            .unwrap_or_else(|| "-".into()),
                        if automation.last_skipped {
                            "skipped".into()
                        } else {
                            match (automation.last_success, &automation.last_error) {
                                (Some(true), _) => "ok".into(),
                                (Some(false), Some(error)) => format!("error: {error}"),
                                (Some(false), None) => "error".into(),
                                (None, _) => "never run".into(),
                            }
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

fn daemon_capabilities_path(paths: &Paths) -> PathBuf {
    paths.data.join("automation-daemon.json")
}

fn running_scheduler_capabilities(paths: &Paths) -> Option<Option<DaemonCapabilities>> {
    let pid = read_pid(paths).filter(|pid| pid_alive(*pid))?;
    Some(
        std::fs::read_to_string(daemon_capabilities_path(paths))
            .ok()
            .and_then(|text| serde_json::from_str::<DaemonCapabilities>(&text).ok())
            .filter(|capabilities| capabilities.pid == pid),
    )
}

fn running_scheduler_supports_gates(paths: &Paths) -> bool {
    match running_scheduler_capabilities(paths) {
        None => true,
        Some(capabilities) => capabilities.is_some_and(|capabilities| capabilities.gates),
    }
}

fn running_scheduler_supports_session_modes(paths: &Paths) -> bool {
    match running_scheduler_capabilities(paths) {
        None => true,
        Some(capabilities) => capabilities.is_some_and(|capabilities| capabilities.session_modes),
    }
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

fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| eyre!("path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    std::io::Write::write_all(file.as_file_mut(), bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    file.persist(path)?;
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
    #[cfg(not(unix))]
    {
        stop_process_tree(pid)
    }
}

fn stop_active_runs(paths: &Paths) {
    let active = paths.data.join("automation-active");
    let Ok(entries) = std::fs::read_dir(active) else {
        return;
    };
    for entry in entries.flatten() {
        let active = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| active_marker(&text));
        if let Some((pid, true)) = active {
            let _ = stop_process_tree(pid);
        }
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
        let _ = std::fs::remove_file(daemon_capabilities_path(paths));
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
    let capabilities = serde_json::to_string(&DaemonCapabilities {
        pid: std::process::id(),
        gates: true,
        session_modes: true,
    })?;
    write_private_atomic(&daemon_capabilities_path(paths), capabilities.as_bytes())?;
    write_private_atomic(
        &pid_path(paths),
        format!("{}\n", std::process::id()).as_bytes(),
    )?;
    std::fs::create_dir_all(automation_log_dir(paths))?;
    let mut tasks: JoinSet<RunOutcome> = JoinSet::new();
    let mut active = HashSet::new();
    loop {
        while let Some(joined) = tasks.try_join_next() {
            match joined {
                Ok(outcome) => {
                    active.remove(&outcome.name);
                    if !outcome.overlapped
                        && !outcome.abandoned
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
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn due(automation: &Automation, now: DateTime<Utc>) -> bool {
    let Some(last) = automation.last_started_at else {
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

enum GateResult {
    Pass,
    Skip(String),
    Fail(String),
}

async fn check_gate(
    script: &str,
    cwd: &Path,
    active: Option<(&ActiveRun, AutomationRunKind)>,
) -> GateResult {
    let mut command = {
        #[cfg(windows)]
        {
            let mut command = tokio::process::Command::new("cmd.exe");
            command.args(["/d", "/s", "/c"]);
            command.raw_arg(format!("\"{script}\""));
            command
        }
        #[cfg(not(windows))]
        {
            let mut command = tokio::process::Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        }
    };
    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return GateResult::Fail(format!("could not start gate script: {error}")),
    };
    if let (Some((active, kind)), Some(pid)) = (active, child.id()) {
        active.update_pid(pid, kind);
    }
    match tokio::time::timeout(GATE_TIMEOUT, child.wait()).await {
        Ok(Ok(status)) if status.success() => GateResult::Pass,
        Ok(Ok(status)) => {
            GateResult::Skip(format!("gate script exited with {status}; prompt not run"))
        }
        Ok(Err(error)) => GateResult::Fail(format!("could not wait for gate script: {error}")),
        Err(_) => {
            if let Some(pid) = child.id() {
                let _ = stop_process_tree(pid);
                let _ = kill_process_tree(pid);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            GateResult::Fail(format!(
                "gate script timed out after {} seconds",
                GATE_TIMEOUT.as_secs()
            ))
        }
    }
}

fn automation_exec_args(
    paths: &Paths,
    automation: &Automation,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
    started_at: DateTime<Utc>,
) -> Vec<std::ffi::OsString> {
    let mut args = vec![
        std::ffi::OsString::from("--engine"),
        std::ffi::OsString::from(engine),
    ];
    for (flag, path) in custom_path_args(paths, explicit_config, explicit_data) {
        args.push(std::ffi::OsString::from(flag));
        args.push(path.into_os_string());
    }
    for arg in ["exec", "-"] {
        args.push(std::ffi::OsString::from(arg));
    }
    let resume_session = (automation.session_mode == AutomationSessionMode::Continue)
        .then_some(automation.last_session.as_deref())
        .flatten();
    if resume_session.is_none() {
        args.push(std::ffi::OsString::from("--cwd"));
        args.push(automation.cwd.clone().into_os_string());
    }
    for arg in ["--permission", automation.permission.as_str(), "--json"] {
        args.push(std::ffi::OsString::from(arg));
    }
    if let Some(session) = resume_session {
        args.push(std::ffi::OsString::from("--session"));
        args.push(std::ffi::OsString::from(session));
    }
    if let Some(account) = &automation.account {
        args.push(std::ffi::OsString::from("--account"));
        args.push(std::ffi::OsString::from(account));
    }
    if let Some(model) = &automation.model {
        args.push(std::ffi::OsString::from("--model"));
        args.push(std::ffi::OsString::from(model));
    }
    if let Some(effort) = &automation.effort {
        args.push(std::ffi::OsString::from("--effort"));
        args.push(std::ffi::OsString::from(effort));
    }
    if let Some(timeout) = automation.timeout_seconds {
        args.push(std::ffi::OsString::from("--timeout"));
        args.push(std::ffi::OsString::from(timeout.to_string()));
    }
    if automation.worktree && resume_session.is_none() {
        args.push(std::ffi::OsString::from("--worktree"));
        args.push(std::ffi::OsString::from("--branch"));
        args.push(std::ffi::OsString::from(automation_branch_name(
            automation.branch.as_deref(),
            started_at,
        )));
    }
    args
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
            skipped: false,
            error: Some("automation is already running".into()),
            session: None,
            log,
            overlapped: true,
            abandoned: false,
        };
    }
    if kind == AutomationRunKind::Scheduled
        && let Some(script) = automation.gate.as_deref()
    {
        let gated = match check_gate(
            script,
            &automation.cwd,
            active.as_ref().map(|active| (active, kind)),
        )
        .await
        {
            GateResult::Pass => None,
            GateResult::Skip(message) => Some((message, true)),
            GateResult::Fail(message) => Some((message, false)),
        };
        if let Some(active) = &active {
            active.update_pid(std::process::id(), kind);
        }
        let current = AutomationStore::load(&automation_store_path(paths))
            .ok()
            .and_then(|store| store.automations.get(&name).cloned());
        if current.as_ref() != Some(&automation) || !automation.enabled {
            let finished_at = Utc::now();
            let log = log_dir.join(format!(
                "{}-{}-gate.jsonl",
                name,
                started_at.format("%Y%m%dT%H%M%SZ")
            ));
            let message = "automation changed or was removed while its gate ran; prompt not run";
            let _ = write_private(&log, format!("{message}\n").as_bytes());
            return RunOutcome {
                name,
                started_at,
                finished_at,
                success: true,
                skipped: true,
                error: None,
                session: None,
                log,
                overlapped: false,
                abandoned: true,
            };
        }
        if let Some((message, skipped)) = gated {
            let finished_at = Utc::now();
            let log = log_dir.join(format!(
                "{}-{}-gate.jsonl",
                name,
                started_at.format("%Y%m%dT%H%M%SZ")
            ));
            let _ = write_private(&log, format!("{message}\n").as_bytes());
            return RunOutcome {
                name,
                started_at,
                finished_at,
                success: skipped,
                skipped,
                error: (!skipped).then_some(message),
                session: None,
                log,
                overlapped: false,
                abandoned: false,
            };
        }
    }

    let mut command = tokio::process::Command::new(
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hyperlattice")),
    );
    command.args(automation_exec_args(
        paths,
        &automation,
        engine,
        explicit_config,
        explicit_data,
        started_at,
    ));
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
        skipped: false,
        error,
        session,
        log,
        overlapped: false,
        abandoned: false,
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
    if !outcome.skipped {
        automation.runs += 1;
    }
    automation.last_started_at = Some(outcome.started_at);
    automation.last_finished_at = Some(outcome.finished_at);
    automation.last_success = (!outcome.skipped).then_some(outcome.success);
    automation.last_skipped = outcome.skipped;
    automation.last_error = outcome.error.clone();
    if let Some(session) = &outcome.session {
        automation.last_session = Some(session.clone());
    }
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
                gate: Some(r#"test -n "$(git status --porcelain)""#.into()),
                session_mode: AutomationSessionMode::Continue,
                enabled: true,
                runs: 0,
                last_started_at: None,
                last_finished_at: None,
                last_success: None,
                last_skipped: false,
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
            loaded.automations["nightly"].session_mode,
            AutomationSessionMode::Continue
        );
        assert_eq!(
            loaded.automations["nightly"].gate.as_deref(),
            Some(r#"test -n "$(git status --porcelain)""#)
        );
    }

    #[test]
    fn automation_stores_default_to_fresh_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        let automation = automation_for_test(temp.path().to_path_buf());
        AutomationStore {
            automations: BTreeMap::from([("nightly".into(), automation)]),
        }
        .save(&path)
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replace("session_mode = \"fresh\"\n", "")).unwrap();
        let loaded = AutomationStore::load(&path).unwrap();
        assert_eq!(
            loaded.automations["nightly"].session_mode,
            AutomationSessionMode::Fresh
        );
    }

    #[test]
    fn automation_exec_args_continue_only_the_previous_session_in_continue_mode() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let mut automation = automation_for_test(temp.path().to_path_buf());
        automation.last_session = Some("session-to-continue".into());
        automation.session_mode = AutomationSessionMode::Continue;
        automation.worktree = true;
        let started_at = Utc::now();
        let args = automation_exec_args(&paths, &automation, "fake", false, false, started_at)
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--session" && pair[1] == "session-to-continue"),
            "{args:?}"
        );
        assert!(!args.iter().any(|arg| arg == "--cwd"), "{args:?}");
        assert!(!args.iter().any(|arg| arg == "--worktree"), "{args:?}");

        automation.session_mode = AutomationSessionMode::Fresh;
        let args = automation_exec_args(&paths, &automation, "fake", false, false, started_at)
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(!args.iter().any(|arg| arg == "--session"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--cwd"), "{args:?}");
        assert!(args.iter().any(|arg| arg == "--worktree"), "{args:?}");
    }

    fn automation_for_test(cwd: PathBuf) -> Automation {
        Automation {
            prompt: "check the repository".into(),
            every_seconds: 60,
            cwd,
            account: None,
            model: None,
            effort: None,
            permission: "auto".into(),
            timeout_seconds: None,
            worktree: false,
            branch: None,
            gate: None,
            session_mode: AutomationSessionMode::Fresh,
            enabled: true,
            runs: 0,
            last_started_at: None,
            last_finished_at: None,
            last_success: None,
            last_skipped: false,
            last_error: None,
            last_session: None,
            last_log: None,
        }
    }

    fn save_test_automation(paths: &Paths, name: &str, automation: &Automation) {
        AutomationStore {
            automations: BTreeMap::from([(name.to_owned(), automation.clone())]),
        }
        .save(&automation_store_path(paths))
        .unwrap();
    }

    #[tokio::test]
    async fn gate_scripts_pass_skip_or_fail() {
        let temp = tempfile::tempdir().unwrap();
        assert!(matches!(
            check_gate("exit 0", temp.path(), None).await,
            GateResult::Pass
        ));
        assert!(matches!(
            check_gate("exit 3", temp.path(), None).await,
            GateResult::Skip(_)
        ));
        assert!(matches!(
            check_gate("exit 0", &temp.path().join("missing"), None).await,
            GateResult::Fail(_)
        ));
    }

    #[tokio::test]
    async fn a_failing_scheduled_gate_skips_the_prompt() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();
        let mut automation = automation_for_test(cwd);
        automation.gate = Some("exit 3".into());
        save_test_automation(&paths, "gated", &automation);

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
        assert!(outcome.skipped);
        assert_eq!(outcome.error, None);
        assert_eq!(outcome.session, None);
        let log = std::fs::read_to_string(outcome.log).unwrap();
        assert!(log.contains("prompt not run"), "{log}");
    }

    #[tokio::test]
    async fn a_changed_automation_abandons_a_stale_skipped_gate() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();
        let mut automation = automation_for_test(cwd);
        automation.gate = Some("exit 3".into());
        save_test_automation(
            &paths,
            "gated",
            &Automation {
                prompt: "replacement prompt".into(),
                ..automation.clone()
            },
        );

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
        assert!(outcome.skipped);
        assert!(outcome.abandoned);
        assert_eq!(outcome.error, None);
    }

    #[tokio::test]
    async fn a_removed_or_changed_automation_does_not_run_after_its_gate_passes() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();
        let mut automation = automation_for_test(cwd);
        automation.gate = Some("exit 0".into());
        let path = automation_store_path(&paths);
        AutomationStore {
            automations: BTreeMap::from([(
                "gated".into(),
                Automation {
                    prompt: "changed while the gate ran".into(),
                    ..automation.clone()
                },
            )]),
        }
        .save(&path)
        .unwrap();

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
        assert!(outcome.skipped);
        assert!(outcome.abandoned);
        assert_eq!(outcome.error, None);
        assert!(
            std::fs::read_to_string(outcome.log)
                .unwrap()
                .contains("prompt not run")
        );
    }

    #[tokio::test]
    async fn a_running_gate_owns_the_active_pid() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();
        let mut automation = automation_for_test(cwd);
        automation.gate = Some("sleep 1; exit 3".into());
        save_test_automation(&paths, "gated", &automation);
        let task_paths = paths.clone();
        let task = tokio::spawn(async move {
            execute_automation(
                &task_paths,
                "gated".into(),
                automation,
                "fake",
                false,
                false,
                AutomationRunKind::Scheduled,
            )
            .await
        });

        let active_path = paths.data.join("automation-active/gated.pid");
        let mut gate_pid = None;
        let mut gate_pid_live = false;
        for _ in 0..100 {
            if let Some((pid, true)) = std::fs::read_to_string(&active_path)
                .ok()
                .and_then(|text| active_marker(&text))
                && pid != std::process::id()
            {
                gate_pid_live = pid_alive(pid);
                gate_pid = Some(pid);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let outcome = task.await.unwrap();
        assert!(outcome.skipped);
        assert!(gate_pid.is_some());
        assert!(gate_pid_live);
    }

    #[tokio::test]
    async fn gated_automations_require_a_gate_aware_running_scheduler() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::write(pid_path(&paths), format!("{}\n", std::process::id())).unwrap();

        let command = || AutomationCommand::Add {
            name: "gated".into(),
            prompt: "check the repository".into(),
            every: "60s".into(),
            cwd: Some(cwd.clone()),
            account: None,
            model: None,
            effort: None,
            permission: Permission::Auto,
            timeout: None,
            worktree: false,
            branch: None,
            gate: Some(Box::new("exit 0".into())),
            session_mode: AutomationSessionMode::Fresh,
            disabled: false,
        };
        let result = run(paths.clone(), command(), "fake", false, false).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("restart the automation scheduler")
        );

        let capabilities = serde_json::to_string(&DaemonCapabilities {
            pid: std::process::id(),
            gates: true,
            session_modes: true,
        })
        .unwrap();
        std::fs::write(daemon_capabilities_path(&paths), capabilities).unwrap();
        run(paths.clone(), command(), "fake", false, false)
            .await
            .unwrap();
        let store = AutomationStore::load(&automation_store_path(&paths)).unwrap();
        assert_eq!(store.automations["gated"].gate.as_deref(), Some("exit 0"));
    }

    #[tokio::test]
    async fn continuing_automations_require_a_session_mode_aware_scheduler() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::write(pid_path(&paths), format!("{}\n", std::process::id())).unwrap();
        std::fs::write(
            daemon_capabilities_path(&paths),
            format!("{{\"pid\":{},\"gates\":true}}", std::process::id()),
        )
        .unwrap();

        let command = || AutomationCommand::Add {
            name: "continuing".into(),
            prompt: "check the repository".into(),
            every: "60s".into(),
            cwd: Some(cwd.clone()),
            account: None,
            model: None,
            effort: None,
            permission: Permission::Auto,
            timeout: None,
            worktree: false,
            branch: None,
            gate: None,
            session_mode: AutomationSessionMode::Continue,
            disabled: false,
        };
        let result = run(paths.clone(), command(), "fake", false, false).await;
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("before adding a continuing automation")
        );

        let capabilities = serde_json::to_string(&DaemonCapabilities {
            pid: std::process::id(),
            gates: true,
            session_modes: true,
        })
        .unwrap();
        std::fs::write(daemon_capabilities_path(&paths), capabilities).unwrap();
        run(paths.clone(), command(), "fake", false, false)
            .await
            .unwrap();
        let store = AutomationStore::load(&automation_store_path(&paths)).unwrap();
        assert_eq!(
            store.automations["continuing"].session_mode,
            AutomationSessionMode::Continue
        );
    }

    #[tokio::test]
    async fn empty_gate_scripts_are_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(&paths.config).unwrap();
        std::fs::create_dir_all(&paths.data).unwrap();
        let cwd = temp.path().join("work");
        std::fs::create_dir(&cwd).unwrap();

        let result = run(
            paths,
            AutomationCommand::Add {
                name: "empty-gate".into(),
                prompt: "check the repository".into(),
                every: "60s".into(),
                cwd: Some(cwd),
                account: None,
                model: None,
                effort: None,
                permission: Permission::Auto,
                timeout: None,
                worktree: false,
                branch: None,
                gate: Some(Box::new("   ".into())),
                session_mode: AutomationSessionMode::Fresh,
                disabled: false,
            },
            "fake",
            false,
            false,
        )
        .await;

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("--gate cannot be empty")
        );
    }

    #[test]
    fn skipped_gate_outcomes_do_not_count_as_prompt_runs() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        let mut store = AutomationStore::default();
        let mut automation = automation_for_test(temp.path().to_path_buf());
        automation.runs = 3;
        automation.last_session = Some("session-to-continue".into());
        store.automations.insert("gated".into(), automation);
        store.save(&path).unwrap();
        let now = Utc::now();
        record_outcome(
            &path,
            &RunOutcome {
                name: "gated".into(),
                started_at: now,
                finished_at: now,
                success: true,
                skipped: true,
                error: None,
                session: None,
                log: temp.path().join("gate.jsonl"),
                overlapped: false,
                abandoned: false,
            },
        )
        .unwrap();

        let loaded = AutomationStore::load(&path).unwrap();
        let automation = &loaded.automations["gated"];
        assert_eq!(automation.runs, 3);
        assert_eq!(automation.last_success, None);
        assert!(automation.last_skipped);
        assert_eq!(automation.last_error, None);
        assert_eq!(
            automation.last_session.as_deref(),
            Some("session-to-continue")
        );
    }

    #[test]
    fn unreadable_automation_store_is_an_error() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        std::fs::create_dir(&path).unwrap();
        assert!(AutomationStore::load(&path).is_err());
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

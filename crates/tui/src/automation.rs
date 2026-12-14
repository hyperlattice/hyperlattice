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
use tokio::io::AsyncWriteExt as _;
use tokio::task::JoinSet;

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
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
        #[arg(
            long,
            value_name = "COMMAND",
            help = "Shell command that must exit 0 before a scheduled run"
        )]
        gate: Option<String>,
        #[arg(long, help = "Run each prompt in a new Git worktree")]
        worktree: bool,
        #[arg(long, help = "Branch name for --worktree")]
        branch: Option<String>,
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
    pub gate_script: Option<String>,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub runs: u64,
    #[serde(default)]
    pub skips: u64,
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

#[derive(Debug, PartialEq, Eq)]
struct ActiveMarker {
    owner_pid: u32,
    scheduled: bool,
    child_pid: Option<u32>,
    token: Option<String>,
}

impl ActiveMarker {
    fn is_live(&self) -> bool {
        pid_alive(self.owner_pid) || self.child_pid.is_some_and(pid_alive)
    }

    fn stop_target_pid(&self) -> u32 {
        self.child_pid.unwrap_or(self.owner_pid)
    }
}

fn parse_active_marker(text: &str) -> Option<ActiveMarker> {
    let mut lines = text.lines();
    let owner_pid = lines.next()?.trim().parse().ok()?;
    let manual = lines
        .next()
        .is_some_and(|kind| kind.trim() == AutomationRunKind::Manual.marker());
    let mut child_pid = None;
    let mut token = None;
    for line in lines {
        let line = line.trim();
        if let Some(value) = line.strip_prefix("child=") {
            child_pid = value.parse().ok();
        } else if let Some(value) = line.strip_prefix("token=")
            && !value.is_empty()
        {
            token = Some(value.to_owned());
        }
    }
    Some(ActiveMarker {
        owner_pid,
        scheduled: !manual,
        child_pid,
        token,
    })
}

#[cfg(test)]
fn active_marker(text: &str) -> Option<(u32, bool)> {
    let marker = parse_active_marker(text)?;
    Some((marker.stop_target_pid(), marker.scheduled))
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
            gate,
            worktree,
            branch,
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
                    gate_script: gate.and_then(|script| {
                        let script = script.trim();
                        (!script.is_empty()).then(|| script.to_owned())
                    }),
                    worktree,
                    branch,
                    enabled: !disabled,
                    runs: 0,
                    skips: 0,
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
                println!("NAME\tENABLED\tEVERY\tRUNS\tSKIPS\tLAST\tSTATUS\tCWD");
                for (name, automation) in &store.automations {
                    println!(
                        "{}\t{}\t{}s\t{}\t{}\t{}\t{}\t{}",
                        name,
                        automation.enabled,
                        automation.every_seconds,
                        automation.runs,
                        automation.skips,
                        automation
                            .last_finished_at
                            .map(|time| time.to_rfc3339())
                            .unwrap_or_else(|| "-".into()),
                        match (
                            automation.last_success,
                            automation.last_skipped,
                            &automation.last_error,
                        ) {
                            (Some(true), true, _) => "skipped".into(),
                            (Some(true), false, _) => "ok".into(),
                            (Some(false), _, Some(error)) => format!("error: {error}"),
                            (Some(false), _, None) => "error".into(),
                            (None, _, _) => "never run".into(),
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

fn format_active_marker(
    owner_pid: u32,
    kind: AutomationRunKind,
    token: &str,
    child_pid: Option<u32>,
) -> String {
    let mut text = format!("{owner_pid}\n{}\ntoken={token}\n", kind.marker());
    if let Some(child_pid) = child_pid {
        text.push_str(&format!("child={child_pid}\n"));
    }
    text
}

fn temp_marker_path(path: &Path, token: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("active");
    path.with_file_name(format!(".{file_name}.{token}.tmp"))
}

fn publish_marker_without_hardlinks(tmp: &Path, path: &Path) -> std::io::Result<()> {
    let _lock = StoreLock::acquire(path)
        .map_err(|_| std::io::Error::other("active marker lock timed out"))?;
    if path.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "active marker already exists",
        ));
    }
    std::fs::rename(tmp, path)
}

struct ActiveRun {
    path: PathBuf,
    owner_pid: u32,
    kind: AutomationRunKind,
    token: String,
}

impl ActiveRun {
    fn acquire(paths: &Paths, name: &str, kind: AutomationRunKind) -> Option<Self> {
        let path = paths
            .data
            .join("automation-active")
            .join(format!("{name}.pid"));
        std::fs::create_dir_all(path.parent()?).ok()?;
        let owner_pid = std::process::id();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let contents = format_active_marker(owner_pid, kind, &token, None);
        let tmp = temp_marker_path(&path, &token);
        write_private(&tmp, contents.as_bytes()).ok()?;
        for _ in 0..4 {
            let link_result = match std::fs::hard_link(&tmp, &path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(error),
                // Filesystems without hard links cannot use a populated link as
                // the atomic publication point. Serialize the existence check and
                // publish the already-populated temporary file atomically instead.
                Err(_) => publish_marker_without_hardlinks(&tmp, &path),
            };
            match link_result {
                Ok(()) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Some(Self {
                        path,
                        owner_pid,
                        kind,
                        token,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    match std::fs::read_to_string(&path) {
                        Ok(text) => {
                            let live =
                                parse_active_marker(&text).is_some_and(|marker| marker.is_live());
                            if live {
                                let _ = std::fs::remove_file(&tmp);
                                return None;
                            }
                            let _ = std::fs::remove_file(&path);
                        }
                        Err(read_error) if read_error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(_) => {
                            let _ = std::fs::remove_file(&tmp);
                            return None;
                        }
                    }
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&tmp);
                    return None;
                }
            }
        }
        let _ = std::fs::remove_file(&tmp);
        None
    }

    fn is_owned(&self) -> bool {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| parse_active_marker(&text))
            .is_some_and(|marker| marker.token.as_deref() == Some(self.token.as_str()))
    }

    fn set_child_pid(&self, child_pid: Option<u32>) {
        if !self.is_owned() {
            return;
        }
        let tmp = temp_marker_path(&self.path, &self.token);
        let contents = format_active_marker(self.owner_pid, self.kind, &self.token, child_pid);
        if write_private(&tmp, contents.as_bytes()).is_ok()
            && std::fs::rename(&tmp, &self.path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

impl Drop for ActiveRun {
    fn drop(&mut self) {
        if self.is_owned() {
            let _ = std::fs::remove_file(&self.path);
        }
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

fn kill_process_tree_hard(pid: u32) -> bool {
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

fn stop_active_runs(paths: &Paths, daemon_pid: u32) {
    let active = paths.data.join("automation-active");
    let Ok(entries) = std::fs::read_dir(active) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("pid") {
            continue;
        }
        let Some(marker) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| parse_active_marker(&text))
        else {
            continue;
        };
        if !marker.scheduled {
            continue;
        }
        let target_pid = marker.stop_target_pid();
        if target_pid != daemon_pid {
            let _ = stop_process_tree(target_pid);
        }
    }
}

fn stop_daemon(paths: &Paths) -> Result<()> {
    let Some(pid) = read_pid(paths) else {
        bail!("automation scheduler is not running");
    };
    stop_active_runs(paths, pid);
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
const GATE_KILL_WAIT: Duration = Duration::from_secs(5);

enum GateOutcome {
    Passed,
    Skipped(String),
    Failed(String),
}

async fn terminate_timed_out_gate(
    child: &mut tokio::process::Child,
    kill_tree: impl FnOnce(u32) -> bool,
    wait_timeout: Duration,
) {
    let killed = child.id().is_some_and(kill_tree);
    if !killed {
        let _ = child.kill().await;
    }
    let _ = tokio::time::timeout(wait_timeout, child.wait()).await;
}

#[cfg(test)]
async fn check_gate(cwd: &Path, script: &str) -> GateOutcome {
    check_gate_inner(cwd, script, None, GATE_TIMEOUT).await
}

async fn check_gate_inner(
    cwd: &Path,
    script: &str,
    active: Option<&ActiveRun>,
    timeout_duration: Duration,
) -> GateOutcome {
    let mut command =
        tokio::process::Command::new(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" });
    if cfg!(windows) {
        command.args(["/d", "/s", "/c"]);
        #[cfg(windows)]
        command.raw_arg(format!("\"{script}\""));
    } else {
        command.args(["-c", script]);
    }
    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return GateOutcome::Failed(format!("gate script could not start: {error}")),
    };
    if let Some(pid) = child.id()
        && let Some(active) = active
    {
        active.set_child_pid(Some(pid));
    }
    let outcome = match tokio::time::timeout(timeout_duration, child.wait()).await {
        Ok(Ok(status)) if status.success() => GateOutcome::Passed,
        Ok(Ok(status)) if status.code().is_some() => {
            GateOutcome::Skipped(format!("gate script exited with {status}"))
        }
        Ok(Ok(status)) => GateOutcome::Failed(format!("gate script terminated ({status})")),
        Ok(Err(error)) => GateOutcome::Failed(format!("gate script could not finish: {error}")),
        Err(_) => {
            terminate_timed_out_gate(&mut child, kill_process_tree_hard, GATE_KILL_WAIT).await;
            GateOutcome::Failed("gate script timed out after 60 seconds".into())
        }
    };
    if let Some(active) = active {
        active.set_child_pid(None);
    }
    outcome
}

fn gate_log_path(log_dir: &Path, name: &str, started_at: DateTime<Utc>) -> PathBuf {
    log_dir.join(format!(
        "{}-{}-gate.jsonl",
        name,
        started_at.format("%Y%m%dT%H%M%SZ")
    ))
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
        };
    }
    if kind == AutomationRunKind::Scheduled
        && let Some(script) = automation.gate_script.as_deref()
    {
        let outcome =
            match check_gate_inner(&automation.cwd, script, active.as_ref(), GATE_TIMEOUT).await {
                GateOutcome::Passed => None,
                GateOutcome::Skipped(message) => Some((message, true)),
                GateOutcome::Failed(message) => Some((message, false)),
            };
        if let Some((message, skipped)) = outcome {
            let finished_at = Utc::now();
            let log = gate_log_path(&log_dir, &name, started_at);
            let contents = format!("{message}\nautomation did not start an agent\n");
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
                success: skipped,
                skipped,
                error: (!skipped).then_some(message),
                session: None,
                log,
                overlapped: false,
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
                active.set_child_pid(Some(pid));
            }
            let prompt = automation.prompt.clone();
            if let Some(mut stdin) = child.stdin.take() {
                tokio::spawn(async move {
                    let _ = stdin.write_all(prompt.as_bytes()).await;
                });
            }
            let output = child.wait_with_output().await;
            if let Some(active) = &active {
                active.set_child_pid(None);
            }
            output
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
    automation.runs += 1;
    automation.skips += u64::from(outcome.skipped);
    automation.last_started_at = Some(outcome.started_at);
    automation.last_finished_at = Some(outcome.finished_at);
    automation.last_success = Some(outcome.success);
    automation.last_skipped = outcome.skipped;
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
                gate_script: Some("test -n \"$(git status --porcelain)\"".into()),
                worktree: true,
                branch: Some("automation".into()),
                enabled: true,
                runs: 0,
                skips: 0,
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
            loaded.automations["nightly"].gate_script.as_deref(),
            Some("test -n \"$(git status --porcelain)\"")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gate_scripts_pass_or_skip_in_the_project_directory() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("gate-marker"), b"").unwrap();
        assert!(matches!(
            check_gate(temp.path(), "test -f gate-marker").await,
            GateOutcome::Passed
        ));
        assert!(matches!(
            check_gate(temp.path(), "exit 7").await,
            GateOutcome::Skipped(_)
        ));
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

    #[cfg(unix)]
    #[tokio::test]
    async fn a_gate_timeout_kills_the_whole_process_group() {
        let temp = tempfile::tempdir().unwrap();
        let child_pid = temp.path().join("child.pid");
        let script = format!("sleep 30 & echo $! > {}; wait", child_pid.display());
        let outcome =
            check_gate_inner(temp.path(), &script, None, Duration::from_millis(500)).await;
        assert!(matches!(outcome, GateOutcome::Failed(_)));
        let pid: u32 = std::fs::read_to_string(child_pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        for _ in 0..50 {
            if !pid_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("gate child process {pid} survived the timeout");
    }

    #[test]
    fn skipped_outcomes_count_skips_separately_from_run_attempts() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        let mut store = AutomationStore::default();
        store.automations.insert(
            "gated".into(),
            Automation {
                prompt: "check".into(),
                every_seconds: 60,
                cwd: PathBuf::from("/tmp"),
                account: None,
                model: None,
                effort: None,
                permission: "auto".into(),
                timeout_seconds: None,
                gate_script: Some("exit 1".into()),
                worktree: false,
                branch: None,
                enabled: true,
                runs: 0,
                skips: 0,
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
        let started_at = Utc::now();
        let outcome = |skipped| RunOutcome {
            name: "gated".into(),
            started_at,
            finished_at: started_at,
            success: true,
            skipped,
            error: None,
            session: None,
            log: PathBuf::from("/tmp/gated.log"),
            overlapped: false,
        };
        record_outcome(&path, &outcome(true)).unwrap();
        record_outcome(&path, &outcome(false)).unwrap();
        let loaded = AutomationStore::load(&path).unwrap();
        assert_eq!(loaded.automations["gated"].runs, 2);
        assert_eq!(loaded.automations["gated"].skips, 1);
    }

    #[test]
    fn a_gate_that_cannot_start_is_a_failure() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("missing");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let outcome = runtime.block_on(check_gate(&missing, "exit 0"));
        assert!(matches!(outcome, GateOutcome::Failed(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signal_terminated_gate_is_a_failure() {
        let temp = tempfile::tempdir().unwrap();
        let outcome = check_gate(temp.path(), "kill -9 $$").await;
        assert!(matches!(outcome, GateOutcome::Failed(_)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stop_daemon_does_not_self_kill_through_post_gate_active_marker() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        std::fs::create_dir_all(paths.data.join("automation-active")).unwrap();
        let mut daemon = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let daemon_pid = daemon.id().unwrap();
        std::fs::write(pid_path(&paths), format!("{daemon_pid}\n")).unwrap();
        std::fs::write(
            paths.data.join("automation-active/gated.pid"),
            format_active_marker(daemon_pid, AutomationRunKind::Scheduled, "tok1", None),
        )
        .unwrap();

        stop_daemon(&paths).unwrap();
        assert!(!pid_path(&paths).exists());
        let _ = tokio::time::timeout(Duration::from_secs(2), daemon.wait()).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn gate_timeout_falls_back_to_child_kill_and_bounds_wait() {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        terminate_timed_out_gate(&mut child, |_| false, Duration::from_secs(2)).await;
        assert!(!pid_alive(pid));

        let mut stuck = tokio::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        terminate_timed_out_gate(&mut stuck, |_| true, Duration::from_millis(100)).await;
        assert!(start.elapsed() < Duration::from_secs(2));
        let _ = stuck.kill().await;
        let _ = stuck.wait().await;
    }

    #[test]
    fn fallback_marker_publish_is_atomic_and_never_overwrites() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("gated.pid");
        let tmp = temp.path().join("tmp-marker");
        std::fs::write(&tmp, "123\nscheduled\ntoken=tok\n").unwrap();

        publish_marker_without_hardlinks(&tmp, &path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "123\nscheduled\ntoken=tok\n"
        );
        assert!(!tmp.exists());

        let contested = temp.path().join("contested-marker");
        std::fs::write(&contested, "456\nscheduled\ntoken=other\n").unwrap();
        let error = publish_marker_without_hardlinks(&contested, &path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "123\nscheduled\ntoken=tok\n"
        );
        assert!(contested.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn active_run_blocks_overlap_across_gate_exit_and_checks_token_on_drop() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let active = ActiveRun::acquire(&paths, "gated", AutomationRunKind::Scheduled).unwrap();
        let mut child = tokio::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .unwrap();
        let child_pid = child.id().unwrap();
        active.set_child_pid(Some(child_pid));
        let _ = child.wait().await;

        assert!(ActiveRun::acquire(&paths, "gated", AutomationRunKind::Manual).is_none());
        active.set_child_pid(None);
        assert!(ActiveRun::acquire(&paths, "gated", AutomationRunKind::Manual).is_none());

        let marker_path = paths.data.join("automation-active/gated.pid");
        let parsed = parse_active_marker(&std::fs::read_to_string(&marker_path).unwrap()).unwrap();
        assert_eq!(parsed.owner_pid, std::process::id());
        assert_eq!(parsed.child_pid, None);
        assert!(parsed.scheduled);

        drop(active);
        assert!(!marker_path.exists());
        assert!(ActiveRun::acquire(&paths, "gated", AutomationRunKind::Manual).is_some());
    }
}

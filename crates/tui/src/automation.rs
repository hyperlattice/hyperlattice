use crate::headless::Permission;
use crate::paths::Paths;
use chrono::{DateTime, Utc};
use clap::Subcommand;
use eyre::{Result, bail, eyre};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::task::JoinSet;

static SCHEDULER_STOPPING: AtomicBool = AtomicBool::new(false);

fn scheduler_stopping() -> bool {
    SCHEDULER_STOPPING.load(Ordering::SeqCst)
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum AutomationCommand {
    #[command(about = "Create a recurring prompt automation")]
    Add {
        name: String,
        prompt: String,
        #[arg(
            long,
            value_name = "DURATION",
            required_unless_present = "after",
            conflicts_with = "after",
            help = "Run interval such as 30s, 15m, 2h, or 1d"
        )]
        every: Option<String>,
        #[arg(
            long,
            value_name = "AUTOMATION",
            help = "Run after another automation succeeds"
        )]
        after: Option<String>,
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
            help = "Reuse the first session created by this automation on later runs"
        )]
        continue_session: bool,
        #[arg(long, value_enum, conflicts_with = "continue_session")]
        session_mode: Option<AutomationSessionMode>,
        #[arg(long, help = "Run each prompt in a new Git worktree")]
        worktree: bool,
        #[arg(long, help = "Branch name for --worktree")]
        branch: Option<String>,
        #[arg(
            long,
            help = "Shell command that must exit 0 before each scheduled run"
        )]
        gate: Option<String>,
        #[arg(long, help = "Share a named concurrency pool with other automations")]
        pool: Option<String>,
        #[arg(
            long,
            requires = "pool",
            help = "Maximum concurrent runs in --pool (default 1); all automations in a pool share one limit"
        )]
        pool_limit: Option<u64>,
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
    #[serde(default)]
    pub id: String,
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
    #[serde(
        default,
        alias = "session_mode",
        deserialize_with = "read_continue_session"
    )]
    pub continue_session: bool,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub gate: Option<String>,
    #[serde(default)]
    pub pool: Option<String>,
    #[serde(default)]
    pub pool_limit: Option<u64>,
    #[serde(default)]
    pub after: Option<String>,
    #[serde(default)]
    pub created_at: Option<DateTime<Utc>>,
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
    #[serde(default)]
    pub last_gate_skipped_at: Option<DateTime<Utc>>,
}

fn read_continue_session<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Mode {
        Flag(bool),
        Named(AutomationSessionMode),
    }
    Ok(match Mode::deserialize(deserializer)? {
        Mode::Flag(flag) => flag,
        Mode::Named(mode) => mode == AutomationSessionMode::Continue,
    })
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

fn controlled_marker_pid(text: &str) -> Option<u32> {
    text.lines().nth(2)?.trim().parse().ok()
}

fn marker_has_live_process(text: &str) -> bool {
    let mut lines = text.lines();
    let Some(owner) = lines.next().and_then(|pid| pid.trim().parse::<u32>().ok()) else {
        return false;
    };
    if pid_alive(owner) {
        return true;
    }
    // Updated markers record the controlled workload on the third line. A
    // legacy marker stored the workload in the first position instead, which
    // is already covered by the owner check above.
    controlled_marker_pid(text).is_some_and(pid_alive)
}

#[derive(Debug)]
struct RunOutcome {
    name: String,
    automation_id: String,
    started_at: DateTime<Utc>,
    finished_at: DateTime<Utc>,
    success: bool,
    error: Option<String>,
    session: Option<String>,
    log: PathBuf,
    overlapped: bool,
    deferred: bool,
    gate_skipped: bool,
}

#[derive(Serialize)]
struct StatusJson<'a> {
    running: bool,
    pid: Option<u32>,
    automations: usize,
    enabled: usize,
    path: &'a Path,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum AutomationSessionMode {
    #[default]
    Fresh,
    Continue,
}
#[derive(Serialize, Deserialize)]
struct DaemonCapabilities {
    pid: u32,
    gates: bool,
    #[serde(default)]
    session_modes: bool,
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
            after,
            cwd,
            account,
            model,
            effort,
            permission,
            timeout,
            continue_session,
            session_mode,
            worktree,
            branch,
            gate,
            pool,
            pool_limit,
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
            if let Some(gate) = &gate
                && gate.trim().is_empty()
            {
                bail!("--gate must not be empty");
            }
            if let Some(pool) = &pool {
                validate_pool_name(pool)?;
            }
            if pool_limit == Some(0) {
                bail!("--pool-limit must be at least 1");
            }
            if pool_limit.is_some_and(|limit| limit > 1024) {
                bail!("--pool-limit must be at most 1024");
            }
            let cwd = cwd.unwrap_or(std::env::current_dir()?).canonicalize()?;
            if !cwd.is_dir() {
                bail!("{} is not a folder", cwd.display());
            }
            let every_seconds = if let Some(every) = &every {
                let seconds = parse_duration_seconds(every)?;
                if seconds == 0 {
                    bail!("--every must be at least one second");
                }
                seconds
            } else {
                0
            };
            let continue_session =
                continue_session || session_mode == Some(AutomationSessionMode::Continue);
            if gate.is_some() && !running_scheduler_supports_gates(&paths) {
                bail!("restart the automation scheduler before adding a gated automation");
            }
            if continue_session && !running_scheduler_supports_session_modes(&paths) {
                bail!("restart the automation scheduler before adding a continuing automation");
            }
            let path = automation_store_path(&paths);
            let _lock = StoreLock::acquire(&path)?;
            let mut store = AutomationStore::load(&path)?;
            if store.automations.contains_key(&name) {
                bail!("automation already exists: {name}");
            }
            let pool_limit = pool
                .as_deref()
                .map(|pool| configure_pool_limit(&store, pool, pool_limit))
                .transpose()?;
            if let Some(parent) = &after {
                validate_after_chain(&store, &name, parent)?;
            }
            store.automations.insert(
                name.clone(),
                Automation {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    prompt,
                    every_seconds,
                    cwd,
                    account,
                    model,
                    effort,
                    permission: permission_name(permission).into(),
                    timeout_seconds: timeout,
                    continue_session,
                    worktree,
                    branch,
                    gate,
                    pool,
                    pool_limit,
                    after,
                    created_at: Some(Utc::now()),
                    enabled: !disabled,
                    runs: 0,
                    last_started_at: None,
                    last_finished_at: None,
                    last_success: None,
                    last_error: None,
                    last_session: None,
                    last_log: None,
                    last_gate_skipped_at: None,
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
                println!("NAME\tENABLED\tEVERY\tRUNS\tMODE\tLAST\tSTATUS\tCWD\tPOOL");
                for (name, automation) in &store.automations {
                    println!(
                        "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                        name,
                        automation.enabled,
                        automation.after.as_deref().map_or_else(
                            || format!("{}s", automation.every_seconds),
                            |parent| format!("after:{parent}"),
                        ),
                        automation.runs,
                        if automation.continue_session {
                            "continue"
                        } else {
                            "new"
                        },
                        automation
                            .last_finished_at
                            .map(|time| time.to_rfc3339())
                            .unwrap_or_else(|| "-".into()),
                        if automation.last_gate_skipped_at.is_some()
                            && automation.last_success.is_none()
                        {
                            "gate skipped".into()
                        } else {
                            match (automation.last_success, &automation.last_error) {
                                (Some(true), _) => "ok".into(),
                                (Some(false), Some(error)) => format!("error: {error}"),
                                (Some(false), None) => "error".into(),
                                (None, _) => "never run".into(),
                            }
                        },
                        automation.cwd.display(),
                        automation.pool.as_deref().map_or("-".into(), |pool| {
                            format!("{pool}/{}", effective_pool_limit(&store, pool))
                        })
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
            let pool_limit = automation
                .pool
                .as_deref()
                .map(|pool| effective_pool_limit(&store, pool));
            let outcome = execute_automation(
                &paths,
                name,
                automation,
                pool_limit,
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

struct ActiveRun {
    path: PathBuf,
    _lock: std::fs::File,
}

fn active_lock_path(marker: &Path) -> PathBuf {
    marker.with_extension("lock")
}

fn open_active_lock(marker: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(marker.parent()?).ok()?;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(active_lock_path(marker))
        .ok()
}

impl ActiveRun {
    fn acquire(paths: &Paths, name: &str, kind: AutomationRunKind) -> Option<Self> {
        let path = paths
            .data
            .join("automation-active")
            .join(format!("{name}.pid"));
        let lock = open_active_lock(&path)?;
        if lock.try_lock().is_err() {
            return None;
        }
        for _ in 0..2 {
            let mut options = std::fs::OpenOptions::new();
            match options.create_new(true).write(true).open(&path) {
                Ok(mut file) => {
                    use std::io::Write as _;
                    writeln!(file, "{}\n{}", std::process::id(), kind.marker()).ok()?;
                    return Some(Self { path, _lock: lock });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let live = std::fs::read_to_string(&path)
                        .ok()
                        .is_some_and(|text| marker_has_live_process(&text));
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
        let _ = write_private(
            &self.path,
            format!("{}\n{}\n{pid}\n", std::process::id(), kind.marker()).as_bytes(),
        );
    }
}

impl Drop for ActiveRun {
    fn drop(&mut self) {
        if !scheduler_stopping() {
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

fn validate_pool_name(name: &str) -> Result<()> {
    if !name.is_empty()
        && !matches!(name, "." | "..")
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Ok(());
    }
    bail!("automation pool names may contain only ASCII letters, digits, '.', '_' and '-'")
}

fn effective_pool_limit(store: &AutomationStore, pool: &str) -> u64 {
    store
        .automations
        .values()
        .filter(|automation| automation.pool.as_deref() == Some(pool))
        .map(|automation| automation.pool_limit.unwrap_or(1))
        .min()
        .unwrap_or(1)
}

fn configure_pool_limit(
    store: &AutomationStore,
    pool: &str,
    requested: Option<u64>,
) -> Result<u64> {
    let existing = store
        .automations
        .values()
        .filter(|automation| automation.pool.as_deref() == Some(pool))
        .map(|automation| automation.pool_limit.unwrap_or(1))
        .min();
    match (existing, requested) {
        (Some(existing), Some(requested)) if existing != requested => bail!(
            "automation pool `{pool}` already uses limit {existing}; remove its automations before changing the limit"
        ),
        (Some(existing), _) => Ok(existing),
        (None, requested) => Ok(requested.unwrap_or(1)),
    }
}

struct PoolSlot {
    file: std::fs::File,
}

impl PoolSlot {
    fn try_acquire(paths: &Paths, pool: &str, limit: u64) -> Option<Self> {
        let dir = paths.data.join("automation-pools").join(pool);
        std::fs::create_dir_all(&dir).ok()?;
        let coordinator = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("lock"))
            .ok()?;
        if coordinator.try_lock().is_err() {
            return None;
        }
        let limit = limit.max(1);
        let mut max_index = limit - 1;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                if let Some(index) = name
                    .strip_suffix(".pid")
                    .and_then(|stem| stem.parse::<u64>().ok())
                {
                    max_index = max_index.max(index);
                }
            }
        }
        let mut active = 0_u64;
        let mut candidate = None;
        for index in 0..=max_index {
            let path = dir.join(format!("{index}.pid"));
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .ok()?;
            match file.try_lock() {
                Ok(()) => {
                    if candidate.is_none() {
                        candidate = Some(file);
                    }
                }
                Err(_) => active += 1,
            }
        }
        if active + u64::from(candidate.is_some()) > limit {
            return None;
        }
        let file = candidate?;
        write_pool_pid(&file, std::process::id());
        Some(Self { file })
    }

    async fn wait(paths: &Paths, pool: &str, limit: u64) -> Self {
        if let Some(slot) = Self::try_acquire(paths, pool, limit) {
            return slot;
        }
        eprintln!("waiting for a place in automation pool `{pool}`");
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Some(slot) = Self::try_acquire(paths, pool, limit) {
                return slot;
            }
        }
    }

    fn update_pid(&self, pid: u32) {
        write_pool_pid(&self.file, pid);
    }
}

#[cfg(unix)]
fn inheritable_pool_slot(slot: &PoolSlot) -> Option<std::os::fd::OwnedFd> {
    // `dup` clears close-on-exec on the copy, so a detached exec child keeps
    // holding the pool lock if the scheduler exits first.
    rustix::io::dup(&slot.file).ok()
}

/// Restores close-on-exec on a pool slot inherited by the immediate exec child.
/// The descriptor stays open until that child exits, but provider processes and
/// their background children cannot inherit it and keep the pool occupied.
#[cfg(unix)]
pub fn adopt_pool_slot_fd(descriptor: std::os::fd::RawFd) {
    use nix028::fcntl::{FcntlArg, FdFlag};
    let _ = nix028::fcntl::fcntl(descriptor, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC));
}

fn write_pool_pid(file: &std::fs::File, pid: u32) {
    use std::io::{Seek as _, SeekFrom, Write as _};
    if file.set_len(0).is_err() {
        return;
    }
    let mut file = file;
    if file.seek(SeekFrom::Start(0)).is_ok() {
        let _ = writeln!(file, "{pid}");
    }
}

const GATE_TIMEOUT: Duration = Duration::from_secs(60);
const GATE_OUTPUT_DRAIN: Duration = Duration::from_millis(200);
const GATE_STOP_GRACE: Duration = Duration::from_millis(200);
const GATE_OUTPUT_BYTES: usize = 4096;

type OutputCapture = Arc<Mutex<Vec<u8>>>;

async fn read_capped<R>(mut reader: R, capture: OutputCapture)
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = [0_u8; 2048];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        if let Ok(mut output) = capture.lock() {
            let remaining = GATE_OUTPUT_BYTES.saturating_sub(output.len());
            output.extend_from_slice(&buffer[..read.min(remaining)]);
        }
    }
}

fn spawn_capped_reader<R>(reader: R) -> (OutputCapture, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let capture = OutputCapture::default();
    let task = tokio::spawn(read_capped(reader, capture.clone()));
    (capture, task)
}

fn captured_output(capture: Option<&OutputCapture>) -> Vec<u8> {
    capture
        .and_then(|capture| capture.lock().ok().map(|output| output.clone()))
        .unwrap_or_default()
}

async fn finish_output_reader(task: &mut Option<tokio::task::JoinHandle<()>>) {
    let Some(mut task) = task.take() else {
        return;
    };
    if tokio::time::timeout(GATE_OUTPUT_DRAIN, &mut task)
        .await
        .is_err()
    {
        task.abort();
    }
}

async fn run_gate(gate: &str, cwd: &Path, active: Option<&ActiveRun>) -> (bool, String, String) {
    let mut command = gate_command(gate);
    command
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return (
                false,
                format!("gate could not start: {error}"),
                String::new(),
            );
        }
    };
    if let (Some(active), Some(pid)) = (active, child.id()) {
        active.update_pid(pid, AutomationRunKind::Scheduled);
    }
    let (stdout_capture, mut stdout_task) = child
        .stdout
        .take()
        .map(spawn_capped_reader)
        .map(|(capture, task)| (Some(capture), Some(task)))
        .unwrap_or((None, None));
    let (stderr_capture, mut stderr_task) = child
        .stderr
        .take()
        .map(spawn_capped_reader)
        .map(|(capture, task)| (Some(capture), Some(task)))
        .unwrap_or((None, None));
    let mut timed_out = false;
    let status = match tokio::time::timeout(GATE_TIMEOUT, child.wait()).await {
        Ok(status) => status.ok(),
        Err(_) => {
            timed_out = true;
            let pid = child.id();
            if let Some(pid) = pid {
                let _ = stop_process_tree(pid);
                tokio::time::sleep(GATE_STOP_GRACE).await;
                // Keep the shell unreaped until its group has been signaled so
                // the operating system cannot recycle its PID during cleanup.
                let _ = kill_process_tree(pid);
            }
            let _ = child.kill().await;
            child.wait().await.ok()
        }
    };
    finish_output_reader(&mut stdout_task).await;
    finish_output_reader(&mut stderr_task).await;
    let stdout = captured_output(stdout_capture.as_ref());
    let stderr = captured_output(stderr_capture.as_ref());
    let mut output = String::new();
    if !stdout.is_empty() {
        output.push_str("[stdout]\n");
        output.push_str(&String::from_utf8_lossy(&stdout));
        if !output.ends_with('\n') {
            output.push('\n');
        }
    }
    if !stderr.is_empty() {
        output.push_str("[stderr]\n");
        output.push_str(&String::from_utf8_lossy(&stderr));
        if !output.ends_with('\n') {
            output.push('\n');
        }
    }
    let passed = !timed_out && status.is_some_and(|status| status.success());
    let reason = if timed_out {
        format!("gate timed out after {} seconds", GATE_TIMEOUT.as_secs())
    } else if let Some(status) = status {
        format!("gate exited with {status}")
    } else {
        "gate status could not be read".into()
    };
    (passed, reason, output)
}

fn gate_command(gate: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut command = tokio::process::Command::new("cmd");
        command.args(["/d", "/s", "/c", gate]);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", gate]);
        command
    }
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
        if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some((_, state)) = stat.rsplit_once(") ")
            && state.starts_with('Z')
        {
            return false;
        }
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

fn signal_process_tree(pid: u32, force: bool) -> bool {
    #[cfg(unix)]
    {
        let Some(pid) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        else {
            return false;
        };
        let signal = if force {
            rustix::process::Signal::KILL
        } else {
            rustix::process::Signal::TERM
        };
        if rustix::process::kill_process_group(pid, signal).is_ok() {
            return true;
        }
        rustix::process::kill_process(pid, signal).is_ok()
    }
    #[cfg(windows)]
    {
        let _ = force;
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
        let _ = (pid, force);
        false
    }
}

fn stop_process_tree(pid: u32) -> bool {
    signal_process_tree(pid, false)
}

fn kill_process_tree(pid: u32) -> bool {
    signal_process_tree(pid, true)
}

fn signal_active_runs(paths: &Paths, force: bool) {
    let active = paths.data.join("automation-active");
    let Ok(entries) = std::fs::read_dir(active) else {
        return;
    };
    for entry in entries.flatten() {
        let active = std::fs::read_to_string(entry.path()).ok();
        let controlled = active
            .as_deref()
            .and_then(|text| active_marker(text).zip(controlled_marker_pid(text)));
        if let Some(((_, true), pid)) = controlled {
            let _ = signal_process_tree(pid, force);
        }
    }
}

fn stop_active_runs(paths: &Paths) {
    signal_active_runs(paths, false);
}

fn kill_active_runs(paths: &Paths) {
    signal_active_runs(paths, true);
}

fn clear_scheduled_active_runs(paths: &Paths) {
    let active = paths.data.join("automation-active");
    let Ok(entries) = std::fs::read_dir(active) else {
        return;
    };
    for entry in entries.flatten() {
        let scheduled = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|text| active_marker(&text))
            .is_some_and(|(_, scheduled)| scheduled);
        if scheduled {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

struct LegacyActiveRun {
    path: PathBuf,
    pid: u32,
    content: String,
    members: Vec<(u32, u64)>,
}

#[cfg(unix)]
fn unix_process_stat(pid: u32) -> Option<(u32, u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    let fields: Vec<&str> = fields.split_whitespace().collect();
    let ppid = fields.get(1)?.parse().ok()?;
    let group = fields.get(2)?.parse().ok()?;
    let started = fields.get(19)?.parse().ok()?;
    Some((ppid, group, started))
}

#[cfg(unix)]
fn unix_process_group_members(group: u32) -> Vec<(u32, u64)> {
    let mut members = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return members;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some((_, process_group, started)) = unix_process_stat(pid)
            && process_group == group
        {
            members.push((pid, started));
        }
    }
    members
}

#[cfg(unix)]
fn signal_process_group_only(pid: u32, force: bool) -> bool {
    let Some(pid) = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw)
    else {
        return false;
    };
    let signal = if force {
        rustix::process::Signal::KILL
    } else {
        rustix::process::Signal::TERM
    };
    rustix::process::kill_process_group(pid, signal).is_ok()
}

fn capture_legacy_active_runs(paths: &Paths, scheduler: u32) -> Vec<LegacyActiveRun> {
    #[cfg(unix)]
    {
        let active = paths.data.join("automation-active");
        let Ok(entries) = std::fs::read_dir(active) else {
            return Vec::new();
        };
        let mut runs = Vec::new();
        for entry in entries.flatten() {
            let Ok(content) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Some((pid, true)) = active_marker(&content) else {
                continue;
            };
            // Legacy schedulers overwrote the owner line with the controlled
            // child. New markers carry the child on a third line. The parent
            // check also avoids treating a replacement scheduler's newly
            // created two-line marker as legacy work.
            if controlled_marker_pid(&content).is_some() {
                continue;
            }
            let Some((parent, group, _)) = unix_process_stat(pid) else {
                continue;
            };
            if parent != scheduler || group != pid {
                continue;
            }
            let members = unix_process_group_members(pid);
            if members.is_empty() {
                continue;
            }
            runs.push(LegacyActiveRun {
                path: entry.path(),
                pid,
                content,
                members,
            });
        }
        runs
    }
    #[cfg(not(unix))]
    {
        let _ = (paths, scheduler);
        Vec::new()
    }
}

fn cleanup_legacy_active_runs(runs: Vec<LegacyActiveRun>) {
    for run in runs {
        let lock_guard = match open_active_lock(&run.path) {
            Some(lock) if lock.try_lock().is_ok() => Some(lock),
            _ => None,
        };
        #[cfg(unix)]
        {
            let members_still_running = || {
                let members = unix_process_group_members(run.pid);
                run.members.iter().any(|member| members.contains(member))
            };
            if members_still_running() {
                let _ = signal_process_group_only(run.pid, false);
                std::thread::sleep(Duration::from_millis(300));
                if members_still_running() {
                    let _ = signal_process_group_only(run.pid, true);
                }
                for _ in 0..40 {
                    if !members_still_running() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            if members_still_running() {
                continue;
            }
        }
        if lock_guard.is_some()
            && std::fs::read_to_string(&run.path).ok().as_deref() == Some(run.content.as_str())
        {
            let _ = std::fs::remove_file(&run.path);
        }
    }
}

fn stop_daemon(paths: &Paths) -> Result<()> {
    let Some(pid) = read_pid(paths) else {
        bail!("automation scheduler is not running");
    };
    let legacy_runs = capture_legacy_active_runs(paths, pid);
    let stopped = stop_process_tree(pid);
    if !stopped {
        bail!("could not stop automation scheduler pid {pid}");
    }
    for _ in 0..50 {
        if !pid_alive(pid) {
            cleanup_legacy_active_runs(legacy_runs);
            if read_pid(paths) == Some(pid) {
                let _ = std::fs::remove_file(pid_path(paths));
            }
            println!("stopped automation scheduler pid {pid}");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!("automation scheduler pid {pid} did not exit after SIGTERM")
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

#[cfg(unix)]
fn shutdown_signal() -> impl std::future::Future<Output = ()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt()).expect("install SIGINT handling");
    let mut terminate = signal(SignalKind::terminate()).expect("install SIGTERM handling");
    async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
    }
}

#[cfg(not(unix))]
fn shutdown_signal() -> impl std::future::Future<Output = ()> {
    async {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn stop_tasks_and_runs(paths: &Paths, tasks: &mut JoinSet<RunOutcome>) {
    SCHEDULER_STOPPING.store(true, Ordering::SeqCst);
    stop_active_runs(paths);
    let stop_grace = tokio::time::Instant::now() + Duration::from_millis(1500);
    while !tasks.is_empty() && tokio::time::Instant::now() < stop_grace {
        match tokio::time::timeout(Duration::from_millis(100), tasks.join_next()).await {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => stop_active_runs(paths),
        }
    }
    if !tasks.is_empty() {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
    stop_active_runs(paths);
    kill_active_runs(paths);
    clear_scheduled_active_runs(paths);
    let _ = std::fs::remove_file(daemon_capabilities_path(paths));
    let _ = std::fs::remove_file(pid_path(paths));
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
    SCHEDULER_STOPPING.store(false, Ordering::SeqCst);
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
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        while let Some(joined) = tasks.try_join_next() {
            match joined {
                Ok(outcome) => {
                    active.remove(&outcome.name);
                    if !outcome.overlapped
                        && !outcome.deferred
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
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {},
                    _ = &mut shutdown => {
                        stop_tasks_and_runs(paths, &mut tasks).await;
                        return Ok(());
                    },
                }
                continue;
            }
        };
        let mut due_automations: Vec<_> = store
            .automations
            .iter()
            .filter(|(name, automation)| {
                automation.enabled && !active.contains(*name) && due(&store, automation, now)
            })
            .collect();
        due_automations.sort_by(|(first_name, first), (second_name, second)| {
            last_pool_attempt(first)
                .cmp(&last_pool_attempt(second))
                .then_with(|| first_name.cmp(second_name))
        });
        for (name, automation) in due_automations {
            let pool_limit = automation
                .pool
                .as_deref()
                .map(|pool| effective_pool_limit(&store, pool));
            active.insert(name.clone());
            let name = name.clone();
            let automation = automation.clone();
            let paths = paths.clone();
            let engine = engine.to_owned();
            tasks.spawn(async move {
                execute_automation(
                    &paths,
                    name,
                    automation,
                    pool_limit,
                    &engine,
                    explicit_config,
                    explicit_data,
                    AutomationRunKind::Scheduled,
                )
                .await
            });
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(2)) => {},
            _ = &mut shutdown => {
                stop_tasks_and_runs(paths, &mut tasks).await;
                return Ok(());
            },
        }
    }
}

fn last_pool_attempt(automation: &Automation) -> Option<DateTime<Utc>> {
    automation
        .last_started_at
        .iter()
        .chain(automation.last_gate_skipped_at.iter())
        .max()
        .cloned()
}

fn validate_after_chain(store: &AutomationStore, name: &str, parent: &str) -> Result<()> {
    if !store.automations.contains_key(parent) {
        bail!("automation not found: {parent}");
    }
    let mut current = Some(parent.to_owned());
    let mut seen = HashSet::new();
    while let Some(step) = current {
        if step == name {
            bail!("--after would create an automation cycle");
        }
        if !seen.insert(step.clone()) {
            break;
        }
        current = store
            .automations
            .get(&step)
            .and_then(|automation| automation.after.clone());
    }
    Ok(())
}

fn due(store: &AutomationStore, automation: &Automation, now: DateTime<Utc>) -> bool {
    if let Some(parent) = &automation.after {
        let Some(parent) = store.automations.get(parent) else {
            return false;
        };
        if parent.last_success != Some(true) {
            return false;
        }
        let Some(finished) = parent.last_finished_at else {
            return false;
        };
        if automation
            .created_at
            .is_some_and(|created| finished <= created)
        {
            return false;
        }
        let last_attempt = automation
            .last_started_at
            .iter()
            .chain(automation.last_gate_skipped_at.iter())
            .max();
        return last_attempt.is_none_or(|attempt| finished > *attempt);
    }
    if let Some(skipped) = automation.last_gate_skipped_at
        && (now - skipped).num_seconds() < automation.every_seconds as i64
    {
        return false;
    }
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

fn continued_session(automation: &Automation) -> Option<&str> {
    automation
        .continue_session
        .then_some(automation.last_session.as_deref())
        .flatten()
}

fn automation_exec_command(
    paths: &Paths,
    automation: &Automation,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
    kind: AutomationRunKind,
    started_at: DateTime<Utc>,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hyperlattice")),
    );
    command.arg("--engine").arg(engine);
    for (flag, path) in custom_path_args(paths, explicit_config, explicit_data) {
        command.arg(flag).arg(path);
    }
    let continued_session = continued_session(automation);
    command.arg("exec").arg("-");
    if continued_session.is_none() {
        command.arg("--cwd").arg(&automation.cwd);
    }
    command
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
    if let Some(session) = continued_session {
        command
            .arg("--session")
            .arg(session)
            .arg("--require-local-session-cwd");
    }
    if automation.worktree && continued_session.is_none() {
        command.arg("--worktree");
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
    command
}

#[allow(clippy::too_many_arguments)]
async fn execute_automation(
    paths: &Paths,
    name: String,
    automation: Automation,
    pool_limit: Option<u64>,
    engine: &str,
    explicit_config: bool,
    explicit_data: bool,
    kind: AutomationRunKind,
) -> RunOutcome {
    let mut started_at = Utc::now();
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
            automation_id: automation.id.clone(),
            name,
            started_at,
            finished_at,
            success: false,
            error: Some("automation is already running".into()),
            session: None,
            log,
            overlapped: true,
            deferred: false,
            gate_skipped: false,
        };
    }
    let mut pool_slot = None;
    if let Some(pool) = &automation.pool {
        let limit = pool_limit.unwrap_or(1);
        pool_slot = if kind == AutomationRunKind::Scheduled {
            PoolSlot::try_acquire(paths, pool, limit)
        } else {
            Some(PoolSlot::wait(paths, pool, limit).await)
        };
        if pool_slot.is_none() {
            let log = log_dir.join(format!(
                "{}-{}-deferred.jsonl",
                name,
                started_at.format("%Y%m%dT%H%M%SZ")
            ));
            return RunOutcome {
                automation_id: automation.id.clone(),
                name,
                started_at,
                finished_at,
                success: false,
                error: None,
                session: None,
                log,
                overlapped: false,
                deferred: true,
                gate_skipped: false,
            };
        }
    }
    if kind == AutomationRunKind::Scheduled
        && let Some(gate) = &automation.gate
    {
        let (passed, reason, output) = run_gate(gate, &automation.cwd, active.as_ref()).await;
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
            let message = "automation changed or was removed while its gate ran. Prompt not run";
            let _ = write_private(&log, format!("{message}\n").as_bytes());
            return RunOutcome {
                name,
                started_at,
                finished_at,
                success: true,
                gate_skipped: true,
                error: None,
                session: None,
                log,
                overlapped: false,
                deferred: true,
                automation_id: automation.id.clone(),
            };
        }
        if !passed {
            let log = log_dir.join(format!(
                "{}-{}-gate-skipped.log",
                name,
                started_at.format("%Y%m%dT%H%M%SZ")
            ));
            let mut contents = output;
            contents.push_str("[gate]\n");
            contents.push_str(&reason);
            contents.push('\n');
            let _ = write_private(&log, contents.as_bytes());
            return RunOutcome {
                automation_id: automation.id.clone(),
                name,
                started_at,
                finished_at: Utc::now(),
                success: false,
                error: Some(reason),
                session: None,
                log,
                overlapped: false,
                deferred: false,
                gate_skipped: true,
            };
        }
    }
    started_at = Utc::now();
    if kind == AutomationRunKind::Scheduled && scheduler_stopping() {
        let log = log_dir.join(format!(
            "{}-{}-stopped.jsonl",
            name,
            started_at.format("%Y%m%dT%H%M%SZ")
        ));
        return RunOutcome {
            automation_id: automation.id.clone(),
            name,
            started_at,
            finished_at: Utc::now(),
            success: false,
            error: Some("automation scheduler is stopping".into()),
            session: None,
            log,
            overlapped: false,
            deferred: false,
            gate_skipped: false,
        };
    }
    let mut command = automation_exec_command(
        paths,
        &automation,
        engine,
        explicit_config,
        explicit_data,
        kind,
        started_at,
    );
    let spawned = {
        #[cfg(unix)]
        let _inherited_pool_slot = pool_slot.as_ref().and_then(inheritable_pool_slot);
        #[cfg(unix)]
        if let Some(slot) = &_inherited_pool_slot {
            use std::os::fd::AsRawFd as _;
            command
                .arg("--inherited-pool-slot-fd")
                .arg(slot.as_raw_fd().to_string());
        }
        command.spawn()
    };
    let output = match spawned {
        Ok(mut child) => {
            if let Some(pid) = child.id() {
                if let Some(active) = &active {
                    active.update_pid(pid, kind);
                }
                if let Some(slot) = &pool_slot {
                    slot.update_pid(pid);
                }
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
            let session = exec_outcome_session(
                &stdout,
                !automation.continue_session || continued_session(&automation).is_some(),
            );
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
        automation_id: automation.id.clone(),
        name,
        started_at,
        finished_at,
        success,
        error,
        session,
        log,
        overlapped: false,
        deferred: false,
        gate_skipped: false,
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

#[derive(Deserialize)]
struct ExecSessionBoundLine {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    resume_session: Option<String>,
}

fn parse_exec_resume_session(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<ExecSessionBoundLine>(line).ok())
        .find_map(|line| {
            (line.kind == "session_bound")
                .then_some(line.resume_session)
                .flatten()
        })
}

fn exec_outcome_session(stdout: &str, allow_result_fallback: bool) -> Option<String> {
    parse_exec_resume_session(stdout).or_else(|| {
        allow_result_fallback
            .then(|| parse_exec_result(stdout).and_then(|result| result.session))
            .flatten()
    })
}

fn record_outcome(path: &Path, outcome: &RunOutcome) -> Result<()> {
    let _lock = StoreLock::acquire(path)?;
    let mut store = AutomationStore::load(path)?;
    let Some(automation) = store.automations.get_mut(&outcome.name) else {
        return Ok(());
    };
    if automation.id != outcome.automation_id {
        return Ok(());
    }
    if outcome.gate_skipped {
        automation.last_gate_skipped_at = Some(outcome.finished_at);
        automation.last_finished_at = Some(outcome.finished_at);
        automation.last_success = None;
        automation.last_error = outcome.error.clone();
        if !automation.continue_session {
            automation.last_session = None;
        }
    } else {
        automation.runs += 1;
        automation.last_started_at = Some(outcome.started_at);
        automation.last_finished_at = Some(outcome.finished_at);
        automation.last_success = Some(outcome.success);
        automation.last_error = outcome.error.clone();
        if outcome.session.is_some() || !automation.continue_session {
            automation.last_session = outcome.session.clone();
        }
        automation.last_gate_skipped_at = None;
    }
    automation.last_log = Some(outcome.log.clone());
    store.save(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_automation(after: Option<&str>) -> Automation {
        Automation {
            id: "test".into(),
            continue_session: false,
            prompt: "check the repository".into(),
            every_seconds: if after.is_some() { 0 } else { 3_600 },
            cwd: PathBuf::from("/tmp"),
            account: None,
            model: None,
            effort: None,
            permission: "auto".into(),
            timeout_seconds: None,
            worktree: false,
            branch: None,
            gate: None,
            pool: None,
            pool_limit: None,
            after: after.map(str::to_owned),
            created_at: Some(Utc::now()),
            enabled: true,
            runs: 0,
            last_started_at: None,
            last_finished_at: None,
            last_success: None,
            last_error: None,
            last_session: None,
            last_log: None,
            last_gate_skipped_at: None,
        }
    }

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
                id: String::new(),
                prompt: "check the repository".into(),
                every_seconds: 3_600,
                cwd: PathBuf::from("/tmp"),
                account: None,
                model: Some("auto".into()),
                effort: None,
                permission: "auto".into(),
                timeout_seconds: Some(60),
                continue_session: true,
                worktree: true,
                branch: Some("automation".into()),
                gate: Some("test -f ready".into()),
                pool: Some("builders".into()),
                pool_limit: Some(2),
                after: Some("prepare".into()),
                created_at: Some(Utc::now()),
                enabled: true,
                runs: 0,
                last_started_at: None,
                last_finished_at: None,
                last_success: None,
                last_error: None,
                last_session: None,
                last_log: None,
                last_gate_skipped_at: None,
            },
        );
        store.save(&path).unwrap();
        let loaded = AutomationStore::load(&path).unwrap();
        assert_eq!(loaded.automations["nightly"].prompt, "check the repository");
        assert!(loaded.automations["nightly"].worktree);
        assert!(loaded.automations["nightly"].continue_session);
        assert_eq!(
            loaded.automations["nightly"].pool.as_deref(),
            Some("builders")
        );
        assert_eq!(loaded.automations["nightly"].pool_limit, Some(2));
        assert_eq!(
            loaded.automations["nightly"].gate.as_deref(),
            Some("test -f ready")
        );
    }
    #[test]
    fn named_session_modes_load_as_continuation_flags() {
        for (mode, expected) in [("continue", true), ("fresh", false)] {
            let config = format!(
                r#"prompt = "review"
every_seconds = 60
cwd = "/tmp"
session_mode = "{mode}""#
            );
            assert_eq!(
                toml::from_str::<Automation>(&config)
                    .unwrap()
                    .continue_session,
                expected
            );
        }
    }

    fn automation_fixture() -> Automation {
        Automation {
            gate: None,
            pool: None,
            pool_limit: None,
            after: None,
            created_at: None,
            last_gate_skipped_at: None,
            id: "automation-1".into(),
            prompt: "check".into(),
            every_seconds: 60,
            cwd: PathBuf::from("/tmp"),
            account: None,
            model: None,
            effort: None,
            permission: "auto".into(),
            timeout_seconds: None,
            continue_session: false,
            worktree: false,
            branch: None,
            enabled: true,
            runs: 0,
            last_started_at: None,
            last_finished_at: None,
            last_success: None,
            last_error: None,
            last_session: None,
            last_log: None,
        }
    }

    #[test]
    fn continued_exec_command_resumes_without_cwd_or_a_new_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let mut automation = automation_fixture();
        automation.continue_session = true;
        automation.worktree = true;
        automation.branch = Some("auto".into());
        automation.last_session = Some("session-1".into());
        let command = automation_exec_command(
            &paths,
            &automation,
            "fake",
            true,
            true,
            AutomationRunKind::Manual,
            Utc::now(),
        );
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--session", "session-1"])
        );
        assert!(args.iter().any(|arg| arg == "--require-local-session-cwd"));
        assert!(!args.iter().any(|arg| arg == "--cwd"));
        assert!(!args.iter().any(|arg| arg == "--worktree"));
        assert!(!args.iter().any(|arg| arg == "--branch"));

        automation.last_session = None;
        let command = automation_exec_command(
            &paths,
            &automation,
            "fake",
            true,
            true,
            AutomationRunKind::Manual,
            Utc::now(),
        );
        let args: Vec<_> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|arg| arg == "--require-local-session-cwd"));
        assert!(args.iter().any(|arg| arg == "--cwd"));
        assert!(args.iter().any(|arg| arg == "--worktree"));
        assert!(args.iter().any(|arg| arg == "--branch"));
    }

    #[test]
    fn exec_output_prefers_the_stable_resume_session() {
        let stdout = concat!(
            "{\"type\":\"session_bound\",\"session\":\"temporary\",\"native_id\":\"native-1\",\"resume_session\":\"stable-1\"}\n",
            "{\"type\":\"result\",\"success\":true,\"session\":\"temporary\"}\n"
        );
        assert_eq!(
            parse_exec_resume_session(stdout).as_deref(),
            Some("stable-1")
        );
        assert_eq!(
            parse_exec_result(stdout)
                .and_then(|result| result.session)
                .as_deref(),
            Some("temporary")
        );
    }

    #[test]
    fn first_run_failure_without_a_binding_does_not_persist_the_draft_session() {
        let stdout = concat!(
            "{\"type\":\"result\",\"success\":false,",
            "\"session\":\"draft-1\",\"error\":\"provider missing\"}\n"
        );
        assert_eq!(exec_outcome_session(stdout, false), None);
        assert_eq!(
            exec_outcome_session(stdout, true).as_deref(),
            Some("draft-1")
        );
    }

    #[test]
    fn stale_replacement_outcome_is_not_recorded() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        let mut replacement = automation_fixture();
        replacement.id = "replacement".into();
        replacement.continue_session = true;
        let mut store = AutomationStore::default();
        store.automations.insert("continued".into(), replacement);
        store.save(&path).unwrap();
        let now = Utc::now();
        record_outcome(
            &path,
            &RunOutcome {
                deferred: false,
                gate_skipped: false,
                name: "continued".into(),
                automation_id: "old-automation".into(),
                started_at: now,
                finished_at: now,
                success: true,
                error: None,
                session: Some("old-session".into()),
                log: PathBuf::from("/tmp/old.log"),
                overlapped: false,
            },
        )
        .unwrap();
        let loaded = AutomationStore::load(&path).unwrap();
        let automation = &loaded.automations["continued"];
        assert_eq!(automation.runs, 0);
        assert_eq!(automation.last_session, None);
        assert_eq!(automation.last_success, None);
    }

    #[test]
    fn continued_session_requires_opt_in_and_a_recorded_session() {
        let mut automation = automation_fixture();
        automation.last_session = Some("session-1".into());
        assert_eq!(continued_session(&automation), None);
        automation.continue_session = true;
        assert_eq!(continued_session(&automation), Some("session-1"));
        automation.last_session = None;
        assert_eq!(continued_session(&automation), None);
    }

    #[test]
    fn failed_continued_runs_keep_their_session_binding() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("automations.toml");
        let mut automation = automation_fixture();
        automation.continue_session = true;
        automation.last_session = Some("session-1".into());
        let mut store = AutomationStore::default();
        store.automations.insert("continued".into(), automation);
        store.save(&path).unwrap();
        let now = Utc::now();
        record_outcome(
            &path,
            &RunOutcome {
                deferred: false,
                gate_skipped: false,
                name: "continued".into(),
                automation_id: "automation-1".into(),
                started_at: now,
                finished_at: now,
                success: false,
                error: Some("transient".into()),
                session: None,
                log: PathBuf::from("/tmp/continued.log"),
                overlapped: false,
            },
        )
        .unwrap();
        let loaded = AutomationStore::load(&path).unwrap();
        assert_eq!(
            loaded.automations["continued"].last_session.as_deref(),
            Some("session-1")
        );
    }

    #[test]
    fn chained_due_ignores_parent_success_before_the_child_existed() {
        let created = Utc::now();
        let before = created - chrono::Duration::seconds(1);
        let later = created + chrono::Duration::seconds(1);
        let mut parent = test_automation(None);
        parent.last_success = Some(true);
        parent.last_finished_at = Some(before);
        let mut child = test_automation(Some("parent"));
        child.created_at = Some(created);
        let mut store = AutomationStore::default();
        store.automations.insert("parent".into(), parent.clone());
        store.automations.insert("child".into(), child.clone());
        assert!(!due(&store, &child, Utc::now()));

        parent.last_finished_at = Some(later);
        store.automations.insert("parent".into(), parent);
        assert!(due(&store, &child, Utc::now()));

        child.last_started_at = Some(later + chrono::Duration::seconds(1));
        assert!(!due(&store, &child, Utc::now()));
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
        assert_eq!(controlled_marker_pid("123\nscheduled\n456\n"), Some(456));
        assert_eq!(controlled_marker_pid("123\nscheduled\n"), None);
    }

    #[test]
    fn active_runs_remain_exclusive_while_their_lock_is_held() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let first = ActiveRun::acquire(&paths, "nightly", AutomationRunKind::Manual).unwrap();
        let marker = paths.data.join("automation-active/nightly.pid");
        std::fs::write(&marker, "999999999\nmanual\n").unwrap();
        assert!(ActiveRun::acquire(&paths, "nightly", AutomationRunKind::Manual).is_none());
        drop(first);
        assert!(ActiveRun::acquire(&paths, "nightly", AutomationRunKind::Manual).is_some());
    }

    #[test]
    fn pool_names_reject_current_and_parent_directories() {
        assert!(validate_pool_name("workers").is_ok());
        assert!(validate_pool_name("workers.v2").is_ok());
        assert!(validate_pool_name(".").is_err());
        assert!(validate_pool_name("..").is_err());
    }

    #[test]
    fn pool_slots_ignore_pid_litter_and_are_exclusive() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let dir = paths.data.join("automation-pools/workers");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0.pid"), "0\n").unwrap();
        let first = PoolSlot::try_acquire(&paths, "workers", 1).unwrap();
        assert!(PoolSlot::try_acquire(&paths, "workers", 1).is_none());
        drop(first);
        assert!(PoolSlot::try_acquire(&paths, "workers", 1).is_some());
    }

    #[test]
    fn reduced_pool_limits_count_locked_high_index_slots() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let dir = paths.data.join("automation-pools/workers");
        std::fs::create_dir_all(&dir).unwrap();
        let high = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("1.pid"))
            .unwrap();
        high.try_lock().unwrap();
        assert!(PoolSlot::try_acquire(&paths, "workers", 1).is_none());
        drop(high);
        assert!(PoolSlot::try_acquire(&paths, "workers", 1).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn adopted_pool_slots_close_before_provider_exec() {
        use nix028::fcntl::{FcntlArg, FdFlag};
        use std::os::fd::AsRawFd as _;

        let temp = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(temp.path().join("slot")).unwrap();
        let inherited = rustix::io::dup(&file).unwrap();
        let raw = inherited.as_raw_fd();
        let before = nix028::fcntl::fcntl(raw, FcntlArg::F_GETFD).unwrap();
        assert!(!FdFlag::from_bits_retain(before).contains(FdFlag::FD_CLOEXEC));
        adopt_pool_slot_fd(raw);
        let after = nix028::fcntl::fcntl(raw, FcntlArg::F_GETFD).unwrap();
        assert!(FdFlag::from_bits_retain(after).contains(FdFlag::FD_CLOEXEC));
    }

    #[cfg(unix)]
    #[test]
    fn inherited_pool_slots_remain_locked_after_scheduler_release() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
        };
        let slot = PoolSlot::try_acquire(&paths, "workers", 1).unwrap();
        let inherited = inheritable_pool_slot(&slot).unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        drop(inherited);
        drop(slot);
        let blocked = PoolSlot::try_acquire(&paths, "workers", 1).is_none();
        let _ = child.kill();
        let _ = child.wait();
        assert!(blocked);
    }
}

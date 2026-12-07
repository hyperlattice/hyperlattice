use chrono::{DateTime, Utc};
pub use hl_core::{
    AccountId, OrchestrationRunId, WorkerDriver, WorkerId, WorkerLabel, WorkerProvider,
    WorkerStatus,
};
use hl_core::{AgentEvent, SessionId, SharedText};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, OrchestratorError>;

pub const LAUNCH_ID_ENV: &str = "HYPERLATTICE_LAUNCH_ID";
pub const LAUNCH_TURN_ENV: &str = "HYPERLATTICE_LAUNCH_TURN";
pub const LAUNCH_WORKER_FILE_ENV: &str = "HYPERLATTICE_LAUNCH_WORKER_FILE";

#[derive(Debug)]
pub enum OrchestratorError {
    Io(std::io::Error),
    Json(serde_json::Error),
    Invalid(String),
}

impl fmt::Display for OrchestratorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Json(error) => write!(f, "{error}"),
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for OrchestratorError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::Invalid(_) => None,
        }
    }
}

impl From<std::io::Error> for OrchestratorError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for OrchestratorError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

fn invalid(message: impl Into<String>) -> OrchestratorError {
    OrchestratorError::Invalid(message.into())
}

pub fn structured_driver(
    provider: WorkerProvider,
    account: Option<AccountId>,
    model: Option<String>,
    effort: Option<String>,
) -> WorkerDriver {
    WorkerDriver::Structured {
        provider,
        account,
        model: model.map(SharedText::from),
        effort: effort.map(SharedText::from),
        session_id: None,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: OrchestrationRunId,
    pub name: Option<String>,
    pub goal: Option<String>,
    pub cwd: PathBuf,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessRecord {
    pub pid: u32,
    pub turn: u64,
    #[serde(default)]
    pub launch_id: String,
    pub started_at: DateTime<Utc>,
    pub stdout: PathBuf,
    pub stderr: PathBuf,
    pub program: PathBuf,
    pub args: Vec<String>,
}

pub struct ProcessLaunch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub stdout: PathBuf,
    pub stderr: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LaunchReservation {
    worker: WorkerRecord,
    turn: u64,
    launch_id: String,
    owner_pid: u32,
    created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OutputCursor {
    pub stdout_offset: u64,
    pub stderr_offset: u64,
    pub session_id: Option<SessionId>,
    #[serde(default)]
    pub native_session_id: Option<String>,
    pub session_cwd: Option<PathBuf>,
    pub session_branch: Option<String>,
    pub result_success: Option<bool>,
    pub result_error: Option<String>,
    pub waiting_for_approval: bool,
    pub waiting_for_input: bool,
    pub cancelled: bool,
    pub event_count: u64,
    pub text_bytes: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerRecord {
    pub id: WorkerId,
    pub run: OrchestrationRunId,
    pub label: WorkerLabel,
    pub driver: WorkerDriver,
    pub status: WorkerStatus,
    pub owns: Vec<String>,
    pub cwd: PathBuf,
    pub worktree: bool,
    pub branch: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub turn: u64,
    pub process: Option<ProcessRecord>,
    pub output: OutputCursor,
    pub error: Option<String>,
}

impl WorkerRecord {
    pub fn session_id(&self) -> Option<SessionId> {
        self.output.session_id
    }

    pub fn native_session_id(&self) -> Option<&str> {
        self.output.native_session_id.as_deref()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ControlPlaneEvent {
    WorkerSpawned {
        worker: WorkerId,
        label: WorkerLabel,
    },
    WorkerStatusChanged {
        worker: WorkerId,
        from: WorkerStatus,
        to: WorkerStatus,
    },
    WorkerOutputDelta {
        worker: WorkerId,
        bytes: u64,
    },
    WorkerCompleted {
        worker: WorkerId,
        success: bool,
        error: Option<String>,
    },
    ContextUpdated {
        key: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub sequence: u64,
    pub run: OrchestrationRunId,
    pub at: DateTime<Utc>,
    pub event: ControlPlaneEvent,
}

pub struct OrchestratorStore {
    root: PathBuf,
    run: RunRecord,
    worker_cache: RefCell<BTreeMap<WorkerId, (std::time::SystemTime, u64, WorkerRecord)>>,
    event_sequence_cache: RefCell<Option<(u64, u64)>>,
}

struct RunLock {
    _file: File,
}

#[cfg(unix)]
fn lock_file(path: &Path) -> Result<RunLock> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)
        .map_err(std::io::Error::from)?;
    Ok(RunLock { _file: file })
}

#[cfg(not(unix))]
fn lock_file(path: &Path) -> Result<RunLock> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)?;
    Ok(RunLock { _file: file })
}

fn secure_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn secure_file(file: &File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing parent"))?;
    fs::create_dir_all(parent)?;
    secure_dir(parent)?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state"),
        std::process::id()
    ));
    {
        let mut file = File::create(&temporary)?;
        secure_file(&file)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, path)?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(Into::into)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    atomic_write(path, &serde_json::to_vec(value)?)?;
    Ok(())
}

impl OrchestratorStore {
    pub fn init(
        root: impl AsRef<Path>,
        name: Option<String>,
        goal: Option<String>,
        cwd: PathBuf,
    ) -> Result<Self> {
        let run = RunRecord {
            id: OrchestrationRunId::random(),
            name,
            goal,
            cwd,
            created_at: Utc::now(),
        };
        let parent = root.as_ref().to_path_buf();
        let root = parent.join(run.id.to_string());
        fs::create_dir_all(root.join("workers"))?;
        fs::create_dir_all(root.join("outputs"))?;
        fs::create_dir_all(root.join("launches"))?;
        fs::create_dir_all(root.join("by-label"))?;
        fs::write(root.join("by-label").join(".complete"), b"")?;
        let store = Self {
            root,
            run,
            worker_cache: RefCell::new(BTreeMap::new()),
            event_sequence_cache: RefCell::new(None),
        };
        store.save_run()?;
        write_current_run(&parent, store.run.id)?;
        Ok(store)
    }

    pub fn open(root: impl AsRef<Path>, run: OrchestrationRunId) -> Result<Self> {
        let root = root.as_ref().join(run.to_string());
        let run_record: RunRecord = read_json(&root.join("run.json"))?;
        let store = Self {
            root,
            run: run_record,
            worker_cache: RefCell::new(BTreeMap::new()),
            event_sequence_cache: RefCell::new(None),
        };
        store.ensure_label_refs()?;
        Ok(store)
    }

    pub fn run(&self) -> &RunRecord {
        &self.run
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock(&self) -> Result<RunLock> {
        lock_file(&self.root.join("run.lock"))
    }

    fn save_run(&self) -> Result<()> {
        write_json(&self.root.join("run.json"), &self.run)
    }

    fn worker_path(&self, worker: WorkerId) -> PathBuf {
        self.root.join("workers").join(format!("{worker}.json"))
    }

    fn label_ref_path(&self, label: &str) -> PathBuf {
        let digest = sha2::Sha256::digest(label.as_bytes());
        let name = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        self.root.join("by-label").join(name)
    }

    fn read_worker_cached(&self, worker: WorkerId) -> Result<WorkerRecord> {
        let path = self.worker_path(worker);
        let metadata = path.metadata()?;
        let key = (metadata.modified()?, metadata.len());
        if let Some((modified, len, cached)) = self.worker_cache.borrow().get(&worker)
            && (*modified, *len) == key
        {
            return Ok(cached.clone());
        }
        let record: WorkerRecord = read_json(&path)?;
        self.worker_cache
            .borrow_mut()
            .insert(worker, (key.0, key.1, record.clone()));
        Ok(record)
    }

    fn scan_worker_files(&self) -> Result<Vec<WorkerRecord>> {
        let mut workers = Vec::new();
        let directory = self.root.join("workers");
        if !directory.exists() {
            return Ok(workers);
        }
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
                workers.push(read_json(&path)?);
            }
        }
        workers.sort_by(|left, right| left.label.cmp(&right.label));
        Ok(workers)
    }

    fn write_label_ref(&self, label: &str, worker: WorkerId) -> Result<()> {
        fs::create_dir_all(self.root.join("by-label"))?;
        let bytes = format!("{label}\n{worker}");
        atomic_write(&self.label_ref_path(label), bytes.as_bytes())?;
        Ok(())
    }

    fn read_label_ref(&self, label: &str) -> Result<Option<WorkerId>> {
        match fs::read_to_string(self.label_ref_path(label)) {
            Ok(text) => {
                let mut lines = text.lines();
                if lines.next() != Some(label) {
                    return Err(invalid("worker label index collision or corruption"));
                }
                let Some(id) = lines.next() else {
                    return Err(invalid("worker label index is truncated"));
                };
                id.parse().map(Some).map_err(|error| {
                    invalid(format!(
                        "worker label index contains an invalid id: {error}"
                    ))
                })
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn ensure_label_refs(&self) -> Result<()> {
        let marker = self.root.join("by-label").join(".complete");
        if marker.exists() {
            return Ok(());
        }
        let _lock = self.lock()?;
        if marker.exists() {
            return Ok(());
        }
        fs::create_dir_all(self.root.join("by-label"))?;
        for worker in self.scan_worker_files()? {
            self.write_label_ref(&worker.label.0, worker.id)?;
        }
        fs::write(marker, b"")?;
        Ok(())
    }

    pub fn add_worker(
        &mut self,
        label: WorkerLabel,
        driver: WorkerDriver,
        owns: Vec<String>,
        cwd: PathBuf,
        worktree: bool,
        branch: Option<String>,
    ) -> Result<WorkerRecord> {
        validate_label(&label.0)?;
        let _lock = self.lock()?;
        if self.find_worker_unlocked(&label.0)?.is_some() {
            return Err(invalid(format!("worker label {label:?} already exists")));
        }
        let now = Utc::now();
        let worker = WorkerRecord {
            id: worker_id_for(self.run.id, &label.0),
            run: self.run.id,
            label: label.clone(),
            driver,
            status: WorkerStatus::Idle,
            owns,
            cwd,
            worktree,
            branch,
            created_at: now,
            updated_at: now,
            turn: 0,
            process: None,
            output: OutputCursor::default(),
            error: None,
        };
        self.save_worker(&worker)?;
        self.write_label_ref(&label.0, worker.id)?;
        drop(_lock);
        self.append_event(ControlPlaneEvent::WorkerSpawned {
            worker: worker.id,
            label,
        })?;
        Ok(worker)
    }

    pub fn workers(&self) -> Result<Vec<WorkerRecord>> {
        self.scan_worker_files()
    }

    fn find_worker_unlocked(&self, label: &str) -> Result<Option<WorkerRecord>> {
        let deterministic = worker_id_for(self.run.id, label);
        if self.worker_path(deterministic).exists() {
            return self.read_worker_cached(deterministic).map(Some);
        }
        if let Some(id) = self.read_label_ref(label)? {
            match self.read_worker_cached(id) {
                Ok(worker) => return Ok(Some(worker)),
                Err(OrchestratorError::Io(error))
                    if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(self
            .scan_worker_files()?
            .into_iter()
            .find(|worker| &*worker.label.0 == label))
    }

    pub fn find_worker(&self, label: &str) -> Result<Option<WorkerRecord>> {
        self.find_worker_unlocked(label)
    }

    pub fn worker(&self, label: &str) -> Result<WorkerRecord> {
        self.find_worker(label)?
            .ok_or_else(|| invalid(format!("no worker matches {label:?}")))
    }

    pub fn save_worker(&self, worker: &WorkerRecord) -> Result<()> {
        let path = self.worker_path(worker.id);
        write_json(&path, worker)?;
        if let Ok(metadata) = path.metadata()
            && let Ok(modified) = metadata.modified()
        {
            self.worker_cache
                .borrow_mut()
                .insert(worker.id, (modified, metadata.len(), worker.clone()));
        }
        Ok(())
    }

    pub fn append_event(&mut self, event: ControlPlaneEvent) -> Result<EventEnvelope> {
        let _lock = self.lock()?;
        let path = self.root.join("events.jsonl");
        let length = path.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        let cached = *self.event_sequence_cache.borrow();
        let sequence = if let Some((cached_length, next)) = cached
            && cached_length == length
        {
            next
        } else {
            read_tail(&path, 8)?
                .into_iter()
                .filter_map(|line| serde_json::from_str::<EventEnvelope>(&line).ok())
                .map(|event| event.sequence)
                .max()
                .unwrap_or(0)
                + 1
        };
        let envelope = EventEnvelope {
            sequence,
            run: self.run.id,
            at: Utc::now(),
            event,
        };
        let mut encoded = serde_json::to_vec(&envelope)?;
        encoded.push(b'\n');
        let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
        secure_file(&file)?;
        file.write_all(&encoded)?;
        self.event_sequence_cache
            .borrow_mut()
            .replace((length + encoded.len() as u64, sequence + 1));
        Ok(envelope)
    }

    pub fn events(&self) -> Result<Vec<EventEnvelope>> {
        let path = self.root.join("events.jsonl");
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = BufReader::new(File::open(path)?);
        let mut events = Vec::new();
        for line in file.lines() {
            let line = line?;
            if !line.trim().is_empty() {
                events.push(serde_json::from_str(&line)?);
            }
        }
        Ok(events)
    }

    pub fn events_tail(&self, tail: usize) -> Result<Vec<EventEnvelope>> {
        let path = self.root.join("events.jsonl");
        let mut events = Vec::new();
        for line in read_tail(&path, tail)? {
            if !line.trim().is_empty() {
                events.push(serde_json::from_str(&line)?);
            }
        }
        Ok(events)
    }

    fn refresh_worker_record(&mut self, mut worker: WorkerRecord) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        worker = self.read_worker_cached(worker.id)?;
        self.reconcile_launch_reservation(&worker)?;
        let before_bytes = worker.output.stdout_offset;
        scan_process_output(&mut worker)?;
        if worker.process.as_ref().is_some_and(|process| {
            !pid_alive(process.pid)
                && worker.output.result_success.is_none()
                && worker.output.result_error.is_none()
        }) {
            scan_process_output(&mut worker)?;
        }
        let output_bytes = worker.output.stdout_offset.saturating_sub(before_bytes);
        let old_status = worker.status;
        worker.status = derive_status(&worker);
        worker.error = worker
            .output
            .result_error
            .clone()
            .or_else(|| worker.output.last_error.clone());
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        drop(_lock);
        if output_bytes > 0 {
            self.append_event(ControlPlaneEvent::WorkerOutputDelta {
                worker: worker.id,
                bytes: output_bytes,
            })?;
        }
        if old_status != worker.status {
            self.append_event(ControlPlaneEvent::WorkerStatusChanged {
                worker: worker.id,
                from: old_status,
                to: worker.status,
            })?;
            if worker.status.terminal() {
                self.append_event(ControlPlaneEvent::WorkerCompleted {
                    worker: worker.id,
                    success: worker.status == WorkerStatus::Done,
                    error: worker.error.clone(),
                })?;
            }
        }
        Ok(worker)
    }

    pub fn refresh_worker(&mut self, label: &str) -> Result<WorkerRecord> {
        let worker = self.worker(label)?;
        self.refresh_worker_record(worker)
    }

    pub fn refresh_workers(&mut self) -> Result<Vec<WorkerRecord>> {
        let workers = self.workers()?;
        let mut refreshed = Vec::with_capacity(workers.len());
        for worker in workers {
            refreshed.push(self.refresh_worker_record(worker)?);
        }
        refreshed.sort_by(|left, right| left.label.cmp(&right.label));
        Ok(refreshed)
    }

    fn launch_reservation_path(&self, worker: WorkerId) -> PathBuf {
        self.root.join("launches").join(format!("{worker}.json"))
    }

    fn read_launch_reservation(&self, worker: WorkerId) -> Result<Option<LaunchReservation>> {
        let path = self.launch_reservation_path(worker);
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path)?;
        Ok(Some(serde_json::from_str(&text)?))
    }

    fn reconcile_launch_reservation(&self, worker: &WorkerRecord) -> Result<()> {
        let Some(reservation) = self.read_launch_reservation(worker.id)? else {
            return Ok(());
        };
        if pid_alive(reservation.owner_pid) {
            return Ok(());
        }
        let _ = fs::remove_file(self.launch_reservation_path(worker.id));
        Ok(())
    }

    pub fn start_worker_turn(
        &mut self,
        label: &str,
        build_launch: impl FnOnce(&WorkerRecord) -> Result<ProcessLaunch>,
    ) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        let mut worker = self.worker(label)?;
        self.reconcile_launch_reservation(&worker)?;
        worker = self.worker(label)?;
        if self.read_launch_reservation(worker.id)?.is_some() {
            return Err(invalid(format!("worker {label:?} is already launching")));
        }
        if matches!(
            worker.status,
            WorkerStatus::Running
                | WorkerStatus::WaitingForApproval
                | WorkerStatus::WaitingForInput
        ) || worker.process.as_ref().is_some_and(|process| {
            pid_alive(process.pid)
                && worker.output.result_success.is_none()
                && !worker.output.cancelled
        }) {
            return Err(invalid(format!("worker {label:?} is already running")));
        }
        let launch = build_launch(&worker)?;
        let turn = worker.turn + 1;
        let launch_id = Uuid::new_v4().to_string();
        fs::create_dir_all(self.root.join("launches"))?;
        let worker_file = std::path::absolute(self.worker_path(worker.id))?;
        let reservation = LaunchReservation {
            worker: worker.clone(),
            turn,
            launch_id: launch_id.clone(),
            owner_pid: std::process::id(),
            created_at: Utc::now(),
        };
        write_json(&self.launch_reservation_path(worker.id), &reservation)?;
        let mut env = launch.env.clone();
        env.insert(LAUNCH_ID_ENV.into(), launch_id.clone());
        env.insert(LAUNCH_TURN_ENV.into(), turn.to_string());
        let pid = match spawn_detached(
            &launch.program,
            &launch.args,
            &worker.cwd,
            &env,
            Some(&worker_file),
            &launch.stdout,
            &launch.stderr,
        ) {
            Ok(pid) => pid,
            Err(error) => {
                let _ = fs::remove_file(self.launch_reservation_path(worker.id));
                return Err(error);
            }
        };
        let process = ProcessRecord {
            pid,
            turn,
            launch_id,
            started_at: Utc::now(),
            stdout: launch.stdout,
            stderr: launch.stderr,
            program: launch.program,
            args: launch.args,
        };
        let old_status = worker.status;
        worker.turn = turn;
        worker.process = Some(process);
        worker.status = WorkerStatus::Running;
        worker.error = None;
        worker.output.result_success = None;
        worker.output.result_error = None;
        worker.output.waiting_for_approval = false;
        worker.output.waiting_for_input = false;
        worker.output.cancelled = false;
        worker.output.last_error = None;
        worker.updated_at = Utc::now();
        if let Err(error) = self.save_worker(&worker) {
            let _ = terminate_pid(pid);
            for _ in 0..200 {
                if !pid_alive(pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let _ = fs::remove_file(self.launch_reservation_path(worker.id));
            return Err(error);
        }
        let _ = fs::remove_file(self.launch_reservation_path(worker.id));
        drop(_lock);
        if old_status != worker.status {
            self.append_event(ControlPlaneEvent::WorkerStatusChanged {
                worker: worker.id,
                from: old_status,
                to: worker.status,
            })?;
        }
        Ok(worker)
    }

    pub fn cancel_worker(&mut self, label: &str) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        let mut worker = self.worker(label)?;
        let old_status = worker.status;
        if old_status.terminal() {
            return Ok(worker);
        }
        if let Some(process) = &worker.process
            && pid_alive(process.pid)
        {
            terminate_pid(process.pid)?;
        }
        worker.status = WorkerStatus::Cancelled;
        worker.output.cancelled = true;
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        drop(_lock);
        if old_status != WorkerStatus::Cancelled {
            self.append_event(ControlPlaneEvent::WorkerStatusChanged {
                worker: worker.id,
                from: old_status,
                to: WorkerStatus::Cancelled,
            })?;
            self.append_event(ControlPlaneEvent::WorkerCompleted {
                worker: worker.id,
                success: false,
                error: Some("cancelled".into()),
            })?;
        }
        Ok(worker)
    }
}

pub fn worker_id_for(run: OrchestrationRunId, label: &str) -> WorkerId {
    let mut hasher = sha2::Sha256::new();
    hasher.update(run.0.as_bytes());
    hasher.update([0]);
    hasher.update(label.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    WorkerId(Uuid::from_bytes(bytes))
}

fn validate_label(label: &str) -> Result<()> {
    if label.trim().is_empty() {
        return Err(invalid("worker label cannot be empty"));
    }
    if label.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(invalid("worker label cannot contain control characters"));
    }
    Ok(())
}

fn write_current_run(root: &Path, run: OrchestrationRunId) -> Result<()> {
    fs::create_dir_all(root)?;
    atomic_write(root.join("current").as_path(), run.to_string().as_bytes())?;
    Ok(())
}

pub fn current_run(root: impl AsRef<Path>) -> Result<Option<OrchestrationRunId>> {
    let path = root.as_ref().join("current");
    match fs::read_to_string(path) {
        Ok(text) => text
            .trim()
            .parse()
            .map(Some)
            .map_err(|error| invalid(format!("invalid current run id: {error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn list_runs(root: impl AsRef<Path>) -> Result<Vec<RunRecord>> {
    let mut runs = Vec::new();
    let directory = root.as_ref();
    if !directory.exists() {
        return Ok(runs);
    }
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if !path.is_dir() {
            continue;
        }
        let run_path = path.join("run.json");
        if run_path.exists() {
            runs.push(read_json(&run_path)?);
        }
    }
    runs.sort_by_key(|run| std::cmp::Reverse(run.created_at));
    Ok(runs)
}

pub fn resolve_run(root: impl AsRef<Path>, selector: Option<&str>) -> Result<OrchestrationRunId> {
    let root = root.as_ref();
    if let Some(selector) = selector {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err(invalid("--run cannot be empty"));
        }
        let runs = list_runs(root)?;
        let mut matches = runs.into_iter().filter(|run| {
            run.id.to_string() == selector
                || run.id.to_string().starts_with(selector)
                || run.name.as_deref() == Some(selector)
        });
        let Some(first) = matches.next() else {
            return Err(invalid(format!(
                "no orchestration run matches {selector:?}"
            )));
        };
        if matches.next().is_some() {
            return Err(invalid(format!(
                "orchestration run selector {selector:?} is ambiguous"
            )));
        }
        return Ok(first.id);
    }
    if let Some(run) = current_run(root)? {
        return Ok(run);
    }
    list_runs(root)?
        .into_iter()
        .next()
        .map(|run| run.id)
        .ok_or_else(|| {
            invalid("no orchestration runs exist; run `hyperlattice orchestrate init` first")
        })
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum HeadlessLine {
    TurnStarted {
        session: SessionId,
        cwd: PathBuf,
        branch: Option<String>,
    },
    SessionBound {
        native_id: Option<String>,
        resume_session: SessionId,
    },
    Agent {
        event: AgentEvent,
    },
    Result {
        success: bool,
        error: Option<String>,
    },
    #[serde(other)]
    Other,
}

fn apply_headless_line(cursor: &mut OutputCursor, line: HeadlessLine) {
    match line {
        HeadlessLine::TurnStarted {
            session,
            cwd,
            branch,
        } => {
            cursor.session_id = Some(session);
            cursor.session_cwd = Some(cwd);
            cursor.session_branch = branch;
            cursor.result_success = None;
            cursor.result_error = None;
            cursor.waiting_for_approval = false;
            cursor.waiting_for_input = false;
        }
        HeadlessLine::SessionBound {
            native_id,
            resume_session,
        } => {
            cursor.session_id = Some(resume_session);
            if native_id.is_some() {
                cursor.native_session_id = native_id;
            }
        }
        HeadlessLine::Agent { event } => {
            cursor.event_count += 1;
            match event {
                AgentEvent::TextDelta(text) | AgentEvent::ThoughtDelta(text) => {
                    cursor.text_bytes += text.len() as u64;
                }
                AgentEvent::PermissionRequest { .. } => {
                    cursor.waiting_for_approval = true;
                }
                AgentEvent::PermissionResolved { .. } => {
                    cursor.waiting_for_approval = false;
                }
                AgentEvent::QuestionRequest { .. } | AgentEvent::PlanProposal(_) => {
                    cursor.waiting_for_input = true;
                }
                AgentEvent::TurnEnded(_) => {
                    cursor.waiting_for_approval = false;
                    cursor.waiting_for_input = false;
                }
                AgentEvent::Error(error) => {
                    cursor.last_error = Some(error.message);
                }
                _ => {}
            }
        }
        HeadlessLine::Result { success, error } => {
            cursor.result_success = Some(success);
            cursor.result_error = error;
            cursor.waiting_for_approval = false;
            cursor.waiting_for_input = false;
        }
        HeadlessLine::Other => {}
    }
}

pub fn scan_headless_output(path: &Path, cursor: &mut OutputCursor) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    let length = path.metadata()?.len();
    if length < cursor.stdout_offset {
        cursor.stdout_offset = 0;
    }
    if length == cursor.stdout_offset {
        return Ok(0);
    }
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(cursor.stdout_offset))?;
    let start = cursor.stdout_offset;
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader.read_line(&mut line)? as u64;
        if read == 0 {
            break;
        }
        if !line.ends_with('\n') {
            break;
        }
        cursor.stdout_offset += read;
        if let Ok(parsed) = serde_json::from_str::<HeadlessLine>(&line) {
            apply_headless_line(cursor, parsed);
        }
    }
    Ok(cursor.stdout_offset - start)
}

pub fn scan_stderr(path: &Path, cursor: &mut OutputCursor) -> Result<u64> {
    if !path.exists() {
        return Ok(0);
    }
    let length = path.metadata()?.len();
    if length < cursor.stderr_offset {
        cursor.stderr_offset = 0;
    }
    if length == cursor.stderr_offset {
        return Ok(0);
    }
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(cursor.stderr_offset))?;
    let mut read = 0_u64;
    let mut tail = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let count = file.read(&mut chunk)? as u64;
        if count == 0 {
            break;
        }
        read += count;
        tail.extend_from_slice(&chunk[..count as usize]);
        if tail.len() > 4096 {
            tail.drain(..tail.len() - 4096);
        }
    }
    cursor.stderr_offset += read;
    if cursor.last_error.is_none() {
        let text = String::from_utf8_lossy(&tail);
        if let Some(last) = text.lines().rfind(|line| !line.trim().is_empty()) {
            cursor.last_error = Some(last.chars().take(500).collect());
        }
    }
    Ok(read)
}

fn scan_process_output(worker: &mut WorkerRecord) -> Result<()> {
    let Some(process) = &worker.process else {
        return Ok(());
    };
    scan_headless_output(&process.stdout, &mut worker.output)?;
    scan_stderr(&process.stderr, &mut worker.output)?;
    if let WorkerDriver::Structured { session_id, .. } = &mut worker.driver {
        *session_id = worker.output.session_id;
    }
    if let Some(session_cwd) = worker.output.session_cwd.clone() {
        worker.cwd = session_cwd;
    }
    if let Some(branch) = worker.output.session_branch.clone()
        && !branch.is_empty()
    {
        worker.branch = Some(branch);
    }
    Ok(())
}

fn derive_status(worker: &WorkerRecord) -> WorkerStatus {
    if worker.output.cancelled {
        return WorkerStatus::Cancelled;
    }
    if worker.output.result_success == Some(false) || worker.output.result_error.is_some() {
        return WorkerStatus::Failed;
    }
    if worker.output.result_success == Some(true) {
        return WorkerStatus::Done;
    }
    if worker
        .process
        .as_ref()
        .is_some_and(|process| pid_alive(process.pid))
    {
        if worker.output.waiting_for_approval {
            return WorkerStatus::WaitingForApproval;
        }
        if worker.output.waiting_for_input {
            return WorkerStatus::WaitingForInput;
        }
        return WorkerStatus::Running;
    }
    if worker.process.is_some() {
        return WorkerStatus::Failed;
    }
    worker.status
}

pub fn spawn_detached(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
    launch_worker_file: Option<&Path>,
    stdout: &Path,
    stderr: &Path,
) -> Result<u32> {
    if let Some(parent) = stdout.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(parent) = stderr.parent() {
        fs::create_dir_all(parent)?;
    }
    let stdout = OpenOptions::new().create(true).append(true).open(stdout)?;
    secure_file(&stdout)?;
    let stderr = OpenOptions::new().create(true).append(true).open(stderr)?;
    secure_file(&stderr)?;
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    for (key, value) in env {
        command.env(key, value);
    }
    if let Some(path) = launch_worker_file {
        command.env(LAUNCH_WORKER_FILE_ENV, path);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    let child = command.spawn()?;
    let pid = child.id();
    let child = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
    let reaper_child = std::sync::Arc::clone(&child);
    if let Err(error) = std::thread::Builder::new()
        .name(format!("orchestrator-reaper-{pid}"))
        .spawn(move || {
            if let Some(mut child) = reaper_child.lock().unwrap().take() {
                let _ = child.wait();
            }
        })
    {
        if let Some(mut child) = child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        return Err(error.into());
    }
    Ok(pid)
}

#[cfg(unix)]
fn pid_raw(pid: u32) -> Option<rustix::process::Pid> {
    rustix::process::Pid::from_raw(pid as i32)
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let Some(pid) = pid_raw(pid) else {
        return false;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        Err(error) => error != rustix::io::Errno::SRCH,
    }
}

#[cfg(not(unix))]
pub fn pid_alive(pid: u32) -> bool {
    let pid_text = pid.to_string();
    let filter = format!("PID eq {pid_text}");
    std::process::Command::new("tasklist")
        .args(["/FI", &filter])
        .output()
        .map(|output| {
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains(&pid_text)
        })
        .unwrap_or(false)
}

#[cfg(unix)]
pub fn terminate_pid(pid: u32) -> std::io::Result<()> {
    let Some(pid) = pid_raw(pid) else {
        return Ok(());
    };
    match rustix::process::kill_process_group(pid, rustix::process::Signal::TERM) {
        Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
        Err(error) => Err(std::io::Error::from(error)),
    }
}

#[cfg(not(unix))]
pub fn terminate_pid(pid: u32) -> std::io::Result<()> {
    let pid_text = pid.to_string();
    let output = std::process::Command::new("taskkill")
        .args(["/PID", &pid_text, "/T", "/F"])
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(std::io::Error::other(
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

pub fn read_tail(path: &Path, lines: usize) -> Result<Vec<String>> {
    if lines == 0 || !path.exists() {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut position = length;
    let mut chunks = Vec::new();
    let mut newlines = 0_usize;
    while position > 0 && newlines <= lines {
        let read_len = 8192_usize.min(position as usize);
        position -= read_len as u64;
        let mut chunk = vec![0_u8; read_len];
        file.seek(SeekFrom::Start(position))?;
        file.read_exact(&mut chunk)?;
        newlines += byte_line_count(&chunk);
        chunks.push(chunk);
    }
    let total = chunks.iter().map(Vec::len).sum();
    let mut bytes = Vec::with_capacity(total);
    for chunk in chunks.iter().rev() {
        bytes.extend_from_slice(chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut rows = text.lines().map(str::to_owned).collect::<Vec<_>>();
    if position > 0 && !rows.is_empty() {
        rows.remove(0);
    }
    if rows.len() > lines {
        rows.drain(..rows.len() - lines);
    }
    Ok(rows)
}

fn byte_line_count(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| **byte == b'\n').count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_bound_output_tracks_the_native_provider_id() {
        let session = SessionId::random();
        let line: HeadlessLine = serde_json::from_str(&format!(
            "{{\"type\":\"session_bound\",\"session\":\"{session}\",\"native_id\":\"thr-native\",\"resume_session\":\"{session}\"}}"
        ))
        .unwrap();
        let mut cursor = OutputCursor::default();
        apply_headless_line(&mut cursor, line);
        assert_eq!(cursor.session_id, Some(session));
        assert_eq!(cursor.native_session_id.as_deref(), Some("thr-native"));
    }

    #[test]
    fn incremental_output_scan_tracks_session_and_result() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("out.ndjson");
        let session = SessionId::random();
        std::fs::write(
            &output,
            format!(
                "{{\"type\":\"turn_started\",\"session\":\"{session}\",\"worktree\":false,\"branch\":\"main\",\"cwd\":\"/tmp\",\"parent\":null}}\n"
            ),
        )
        .unwrap();
        let mut cursor = OutputCursor::default();
        assert_eq!(scan_headless_output(&output, &mut cursor).unwrap(), 133);
        assert_eq!(cursor.session_id, Some(session));
        let offset = cursor.stdout_offset;
        std::fs::write(
            &output,
            format!(
                "{{\"type\":\"turn_started\",\"session\":\"{session}\",\"worktree\":false,\"branch\":\"main\",\"cwd\":\"/tmp\",\"parent\":null}}\n{{\"type\":\"agent\",\"session\":\"{session}\",\"event\":{{\"TextDelta\":\"hello\"}}}}\n{{\"type\":\"result\",\"success\":true,\"response\":\"hello\",\"session\":\"{session}\",\"error\":null,\"usage\":null}}\n"
            ),
        )
        .unwrap();
        assert!(scan_headless_output(&output, &mut cursor).unwrap() > 0);
        assert_eq!(cursor.result_success, Some(true));
        assert!(cursor.stdout_offset > offset);
    }

    #[test]
    fn tail_reads_only_requested_lines() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("out.log");
        std::fs::write(&output, "one\ntwo\nthree\nfour\n").unwrap();
        assert_eq!(read_tail(&output, 2).unwrap(), vec!["three", "four"]);
    }

    #[test]
    fn tail_handles_multiple_chunks_without_reversing_text() {
        let temporary = tempfile::tempdir().unwrap();
        let output = temporary.path().join("out.log");
        let rows = (0..2_000)
            .map(|index| format!("row-{index:04}-{}", "x".repeat(20)))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&output, format!("{rows}\n")).unwrap();
        let tail = read_tail(&output, 3).unwrap();
        assert_eq!(tail.len(), 3);
        assert!(tail[0].starts_with("row-1997-"));
        assert!(tail[1].starts_with("row-1998-"));
        assert!(tail[2].starts_with("row-1999-"));
    }

    #[test]
    fn store_assigns_events_and_workers() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        let worker = store
            .add_worker(
                WorkerLabel::new("worker"),
                structured_driver(WorkerProvider::Hyperlattice, None, None, None),
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        assert_eq!(store.worker("worker").unwrap().id, worker.id);
        assert_eq!(store.events().unwrap().len(), 1);
        assert_eq!(current_run(temporary.path()).unwrap(), Some(store.run().id));
    }
    #[test]
    fn cancellation_survives_later_turn_output() {
        let mut cursor = OutputCursor {
            cancelled: true,
            ..OutputCursor::default()
        };
        apply_headless_line(
            &mut cursor,
            HeadlessLine::Agent {
                event: AgentEvent::TurnEnded(hl_core::StopReason::Cancelled),
            },
        );
        assert!(cursor.cancelled);
    }

    #[test]
    fn failed_start_preserves_the_previous_turn() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        let mut worker = store
            .add_worker(
                WorkerLabel::new("worker"),
                structured_driver(WorkerProvider::Hyperlattice, None, None, None),
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        worker.status = WorkerStatus::Done;
        worker.turn = 1;
        worker.process = Some(ProcessRecord {
            pid: (i32::MAX - 1) as u32,
            turn: 1,
            launch_id: "test-launch".into(),
            started_at: Utc::now(),
            stdout: temporary.path().join("previous.stdout.ndjson"),
            stderr: temporary.path().join("previous.stderr.log"),
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "true".into()],
        });
        store.save_worker(&worker).unwrap();
        let error = store
            .start_worker_turn("worker", |_| {
                Ok(ProcessLaunch {
                    program: PathBuf::from("/definitely/missing/hyperlattice"),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    stdout: temporary.path().join("next.stdout.ndjson"),
                    stderr: temporary.path().join("next.stderr.log"),
                })
            })
            .unwrap_err();
        assert!(!error.to_string().is_empty());
        let after = store.worker("worker").unwrap();
        assert_eq!(after.status, WorkerStatus::Done);
        assert_eq!(after.turn, 1);
        assert_eq!(
            after.process.as_ref().map(|process| process.stdout.clone()),
            Some(temporary.path().join("previous.stdout.ndjson"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn launch_worker_file_uses_the_native_symlink_path() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::ffi::OsStringExt as _;

        let temporary = tempfile::tempdir().unwrap();
        let target = temporary
            .path()
            .join(OsString::from_vec(b"target-\xff".to_vec()));
        std::fs::create_dir(&target).unwrap();
        let link = temporary.path().join("data-link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut store = OrchestratorStore::init(
            link.join("orchestrator"),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        store
            .add_worker(
                WorkerLabel::new("worker"),
                structured_driver(WorkerProvider::Hyperlattice, None, None, None),
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        let stdout = temporary.path().join("launch-path.stdout");
        store
            .start_worker_turn("worker", |_| {
                Ok(ProcessLaunch {
                    program: PathBuf::from("/bin/sh"),
                    args: vec![
                        "-c".into(),
                        "printenv HYPERLATTICE_LAUNCH_WORKER_FILE".into(),
                    ],
                    env: BTreeMap::new(),
                    stdout: stdout.clone(),
                    stderr: temporary.path().join("launch-path.stderr"),
                })
            })
            .unwrap();
        let mut bytes = Vec::new();
        for _ in 0..100 {
            bytes = std::fs::read(&stdout).unwrap_or_default();
            if !bytes.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        let worker = store.worker("worker").unwrap();
        let expected = std::path::absolute(store.worker_path(worker.id)).unwrap();
        assert_eq!(bytes, expected.as_os_str().as_bytes());
        assert!(!bytes.windows(3).any(|bytes| bytes == [0xef, 0xbf, 0xbd]));
    }

    #[test]
    fn active_launch_reservation_blocks_another_start() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        let worker = store
            .add_worker(
                WorkerLabel::new("worker"),
                structured_driver(WorkerProvider::Hyperlattice, None, None, None),
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        let reservation = LaunchReservation {
            worker: worker.clone(),
            turn: 1,
            launch_id: "active-launch".into(),
            owner_pid: std::process::id(),
            created_at: Utc::now(),
        };
        write_json(&store.launch_reservation_path(worker.id), &reservation).unwrap();
        let error = store
            .start_worker_turn("worker", |_| {
                Ok(ProcessLaunch {
                    program: PathBuf::from("/bin/sh"),
                    args: vec!["-c".into(), "true".into()],
                    env: BTreeMap::new(),
                    stdout: temporary.path().join("next.stdout"),
                    stderr: temporary.path().join("next.stderr"),
                })
            })
            .unwrap_err();
        assert!(error.to_string().contains("already launching"));
    }

    #[test]
    fn dead_uncommitted_launch_reservation_is_discarded() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        let worker = store
            .add_worker(
                WorkerLabel::new("worker"),
                structured_driver(WorkerProvider::Hyperlattice, None, None, None),
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        let reservation = LaunchReservation {
            worker: worker.clone(),
            turn: 1,
            launch_id: "test-launch".into(),
            owner_pid: (i32::MAX - 1) as u32,
            created_at: Utc::now(),
        };
        write_json(&store.launch_reservation_path(worker.id), &reservation).unwrap();
        let _ = store.refresh_worker("worker").unwrap();
        assert!(!store.launch_reservation_path(worker.id).exists());
    }

    #[test]
    fn dead_committed_launch_reservation_is_discarded() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        let mut worker = store
            .add_worker(
                WorkerLabel::new("worker"),
                structured_driver(WorkerProvider::Hyperlattice, None, None, None),
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        worker.turn = 1;
        worker.process = Some(ProcessRecord {
            pid: (i32::MAX - 1) as u32,
            turn: 1,
            launch_id: "test-launch".into(),
            started_at: Utc::now(),
            stdout: temporary.path().join("worker.stdout"),
            stderr: temporary.path().join("worker.stderr"),
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "true".into()],
        });
        store.save_worker(&worker).unwrap();
        let reservation = LaunchReservation {
            worker,
            turn: 1,
            launch_id: "test-launch".into(),
            owner_pid: (i32::MAX - 1) as u32,
            created_at: Utc::now(),
        };
        write_json(
            &store.launch_reservation_path(reservation.worker.id),
            &reservation,
        )
        .unwrap();
        let refreshed = store.refresh_worker("worker").unwrap();
        assert_eq!(refreshed.process.as_ref().unwrap().launch_id, "test-launch");
        assert!(
            !store
                .launch_reservation_path(reservation.worker.id)
                .exists()
        );
    }

    #[cfg(unix)]
    #[test]
    fn control_plane_files_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        store
            .append_event(ControlPlaneEvent::ContextUpdated { key: "test".into() })
            .unwrap();
        let run_dir = temporary.path().join(store.run().id.to_string());
        assert_eq!(
            run_dir.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            run_dir
                .join("run.json")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            run_dir
                .join("events.jsonl")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

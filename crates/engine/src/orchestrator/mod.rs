mod io;
mod launch;
mod process;
mod store;

use chrono::{DateTime, Utc};
pub use hl_core::{
    AccountId, OrchestrationRunId, WorkerDriver, WorkerId, WorkerLabel, WorkerProvider,
    WorkerStatus,
};
use hl_core::{SessionId, SharedText};
use io::{atomic_write, read_json};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub use io::RunLock;
pub use launch::spawn_detached;
pub use process::cancellation_request_active;
pub use process::{pid_alive, read_tail, scan_headless_output, scan_stderr, terminate_pid};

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

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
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
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub cancel_owner_pid: Option<u32>,
    #[serde(default)]
    pub cancel_requested_at: Option<DateTime<Utc>>,
    pub event_count: u64,
    pub text_bytes: u64,
    #[serde(default)]
    pub output_bytes: u64,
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

pub fn validate_label(label: &str) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::io::write_json;
    use super::launch::LaunchReservation;
    use super::process::{HeadlessLine, apply_headless_line};
    use super::*;
    use hl_core::AgentEvent;
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::time::Duration;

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

    #[test]
    fn cancelled_structured_workers_cannot_start_new_turns() {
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
        worker.status = WorkerStatus::Cancelled;
        store.save_worker(&worker).unwrap();
        let error = store
            .start_worker_turn("worker", |_| {
                Ok(ProcessLaunch {
                    program: PathBuf::from("/bin/sh"),
                    args: vec!["-c".into(), "true".into()],
                    env: BTreeMap::new(),
                    stdout: temporary.path().join("worker.stdout"),
                    stderr: temporary.path().join("worker.stderr"),
                })
            })
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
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

    #[test]
    fn terminal_updates_are_deferred_while_cancellation_is_pending() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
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
        store
            .update_worker("worker", |worker| worker.status = WorkerStatus::Running)
            .unwrap();
        store.request_worker_cancellation("worker").unwrap();
        store
            .update_worker("worker", |worker| {
                worker.status = WorkerStatus::Done;
                worker.error = None;
            })
            .unwrap();
        assert_eq!(
            store.worker("worker").unwrap().status,
            WorkerStatus::Running
        );
        store.clear_worker_cancellation("worker").unwrap();
        store
            .update_worker("worker", |worker| worker.status = WorkerStatus::Done)
            .unwrap();
        assert_eq!(store.worker("worker").unwrap().status, WorkerStatus::Done);
    }

    #[test]
    fn unregistered_pty_cancellation_is_finalized_under_the_store_lock() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        store
            .add_worker(
                WorkerLabel::new("worker"),
                WorkerDriver::PtyMux {
                    server: None,
                    session: None,
                    pane: None,
                    command: vec!["sh".into()],
                },
                Vec::new(),
                PathBuf::from("/tmp"),
                false,
                None,
            )
            .unwrap();
        let worker = store.request_worker_cancellation("worker").unwrap();
        assert_eq!(worker.status, WorkerStatus::Cancelled);
        assert!(worker.output.cancelled);
        assert!(!worker.output.cancel_requested);
    }

    #[test]
    fn stale_cancellation_lease_can_be_reacquired() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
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
        store
            .update_worker("worker", |worker| worker.status = WorkerStatus::Running)
            .unwrap();
        store.request_worker_cancellation("worker").unwrap();
        let mut worker = store.worker("worker").unwrap();
        worker.output.cancel_owner_pid = Some((i32::MAX - 1) as u32);
        worker.output.cancel_requested_at = Some(Utc::now() - chrono::Duration::minutes(5));
        store.save_worker(&worker).unwrap();
        let worker = store.request_worker_cancellation("worker").unwrap();
        assert_eq!(worker.output.cancel_owner_pid, Some(std::process::id()));
        assert!(
            Utc::now()
                .signed_duration_since(worker.output.cancel_requested_at.unwrap())
                .num_seconds()
                < 60
        );
    }

    #[test]
    fn abandoned_cancellation_request_does_not_block_completion() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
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
        store
            .update_worker("worker", |worker| worker.status = WorkerStatus::Running)
            .unwrap();
        store.request_worker_cancellation("worker").unwrap();
        let mut worker = store.worker("worker").unwrap();
        worker.output.cancel_owner_pid = Some((i32::MAX - 1) as u32);
        store.save_worker(&worker).unwrap();
        store
            .update_worker("worker", |worker| worker.status = WorkerStatus::Done)
            .unwrap();
        let worker = store.worker("worker").unwrap();
        assert_eq!(worker.status, WorkerStatus::Done);
        assert!(!worker.output.cancel_requested);
    }

    #[test]
    fn events_since_from_offset_pages_without_rereading() {
        let temporary = tempfile::tempdir().unwrap();
        let mut store = OrchestratorStore::init(
            temporary.path(),
            Some("test".into()),
            None,
            PathBuf::from("/tmp"),
        )
        .unwrap();
        for index in 0..5 {
            store
                .append_event(ControlPlaneEvent::ContextUpdated {
                    key: format!("key-{index}"),
                })
                .unwrap();
        }
        let (first, offset, has_more) = store.events_since_from_offset(0, 0, 2).unwrap();
        assert_eq!(
            first.iter().map(|event| event.sequence).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(has_more);
        let (second, offset, has_more) = store.events_since_from_offset(2, offset, 2).unwrap();
        assert_eq!(
            second
                .iter()
                .map(|event| event.sequence)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        assert!(has_more);
        let (third, offset, has_more) = store.events_since_from_offset(4, offset, 2).unwrap();
        assert_eq!(
            third.iter().map(|event| event.sequence).collect::<Vec<_>>(),
            vec![5]
        );
        assert!(!has_more);
        let (empty, empty_offset, empty_more) =
            store.events_since_from_offset(5, offset, 2).unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty_offset, offset);
        assert!(!empty_more);

        let envelope = EventEnvelope {
            sequence: 6,
            run: store.run().id,
            at: Utc::now(),
            event: ControlPlaneEvent::ContextUpdated {
                key: "key-5".into(),
            },
        };
        let mut encoded = serde_json::to_vec(&envelope).unwrap();
        encoded.push(b'\n');
        let split = encoded.len() / 2;
        let path = store.root().join("events.jsonl");
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&encoded[..split])
            .unwrap();
        let (empty, empty_offset, empty_more) =
            store.events_since_from_offset(5, offset, 2).unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty_offset, offset);
        assert!(!empty_more);
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&encoded[split..])
            .unwrap();
        let (events, _, has_more) = store.events_since_from_offset(5, offset, 2).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].sequence, 6);
        assert!(!has_more);
    }
}

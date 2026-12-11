use super::io::{secure_file, write_json};
use super::process::{pid_alive, terminate_pid};
use super::{
    ControlPlaneEvent, LAUNCH_ID_ENV, LAUNCH_TURN_ENV, LAUNCH_WORKER_FILE_ENV, OrchestratorStore,
    ProcessLaunch, ProcessRecord, Result, WorkerId, WorkerRecord, WorkerStatus, invalid,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct LaunchReservation {
    pub(super) worker: WorkerRecord,
    pub(super) turn: u64,
    pub(super) launch_id: String,
    pub(super) owner_pid: u32,
    pub(super) created_at: DateTime<Utc>,
}

impl OrchestratorStore {
    pub(super) fn launch_reservation_path(&self, worker: WorkerId) -> PathBuf {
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

    pub(super) fn reconcile_launch_reservation(&self, worker: &WorkerRecord) -> Result<()> {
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
        if worker.status == WorkerStatus::Cancelled {
            return Err(invalid(format!("worker {label:?} is cancelled")));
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

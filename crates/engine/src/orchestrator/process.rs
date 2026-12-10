use super::{
    ControlPlaneEvent, OrchestratorStore, OutputCursor, Result, WorkerDriver, WorkerRecord,
    WorkerStatus,
};
use chrono::Utc;
use hl_core::{AgentEvent, SessionId};
use serde::Deserialize;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum HeadlessLine {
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

pub(super) fn apply_headless_line(cursor: &mut OutputCursor, line: HeadlessLine) {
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
        cursor.output_bytes = cursor.stdout_offset;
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

const CANCEL_LEASE_SECONDS: i64 = 30;

pub fn cancellation_request_active(worker: &WorkerRecord) -> bool {
    if !worker.output.cancel_requested {
        return false;
    }
    let Some(owner) = worker.output.cancel_owner_pid else {
        return false;
    };
    let Some(requested_at) = worker.output.cancel_requested_at else {
        return false;
    };
    pid_alive(owner)
        && Utc::now().signed_duration_since(requested_at).num_seconds() <= CANCEL_LEASE_SECONDS
}

fn clear_cancellation_request(worker: &mut WorkerRecord) {
    worker.output.cancel_requested = false;
    worker.output.cancel_owner_pid = None;
    worker.output.cancel_requested_at = None;
}

impl OrchestratorStore {
    fn refresh_worker_record(&mut self, mut worker: WorkerRecord) -> Result<WorkerRecord> {
        worker = self.read_worker_cached(worker.id)?;
        if worker.status.terminal() {
            return Ok(worker);
        }
        let _lock = self.lock()?;
        worker = self.read_worker_cached(worker.id)?;
        if worker.status.terminal() {
            return Ok(worker);
        }
        self.reconcile_launch_reservation(&worker)?;
        let before_bytes = worker.output.stdout_offset;
        let before_output = worker.output.clone();
        let before_error = worker.error.clone();
        let before_cwd = worker.cwd.clone();
        let before_branch = worker.branch.clone();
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
        let changed = worker.output != before_output
            || worker.status != old_status
            || worker.error != before_error
            || worker.cwd != before_cwd
            || worker.branch != before_branch;
        if changed {
            worker.updated_at = Utc::now();
            self.save_worker(&worker)?;
        }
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

    pub fn update_worker(
        &mut self,
        label: &str,
        update: impl FnOnce(&mut WorkerRecord),
    ) -> Result<WorkerRecord> {
        Ok(self.update_worker_inner(label, |_| true, update, false)?.0)
    }

    pub fn update_worker_even_terminal(
        &mut self,
        label: &str,
        update: impl FnOnce(&mut WorkerRecord),
    ) -> Result<WorkerRecord> {
        Ok(self.update_worker_inner(label, |_| true, update, true)?.0)
    }

    pub fn update_worker_guarded(
        &mut self,
        label: &str,
        guard: impl FnOnce(&WorkerRecord) -> bool,
        update: impl FnOnce(&mut WorkerRecord),
    ) -> Result<(WorkerRecord, bool)> {
        self.update_worker_inner(label, guard, update, false)
    }

    fn update_worker_inner(
        &mut self,
        label: &str,
        guard: impl FnOnce(&WorkerRecord) -> bool,
        update: impl FnOnce(&mut WorkerRecord),
        allow_terminal: bool,
    ) -> Result<(WorkerRecord, bool)> {
        let _lock = self.lock()?;
        let mut worker = self.worker(label)?;
        let old_status = worker.status;
        let old_error = worker.error.clone();
        if (old_status.terminal() && !allow_terminal) || !guard(&worker) {
            return Ok((worker, false));
        }
        let cancellation_active = cancellation_request_active(&worker);
        update(&mut worker);
        if worker.output.cancel_requested {
            if worker.status.terminal() {
                if cancellation_active
                    && worker.status != WorkerStatus::Cancelled
                    && !old_status.terminal()
                {
                    worker.status = old_status;
                    worker.error = old_error;
                } else {
                    clear_cancellation_request(&mut worker);
                }
            } else if !cancellation_active {
                clear_cancellation_request(&mut worker);
            }
        }
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        drop(_lock);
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
        Ok((worker, true))
    }

    pub fn request_worker_cancellation(&mut self, label: &str) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        let mut worker = self.worker(label)?;
        if worker.status.terminal()
            || (worker.output.cancel_requested && cancellation_request_active(&worker))
        {
            return Ok(worker);
        }
        if matches!(&worker.driver, WorkerDriver::PtyMux { pane: None, .. }) {
            return self.cancel_worker_with_held_lock(label);
        }
        worker.output.cancel_requested = true;
        worker.output.cancel_owner_pid = Some(std::process::id());
        worker.output.cancel_requested_at = Some(Utc::now());
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        Ok(worker)
    }

    pub fn clear_worker_cancellation(&mut self, label: &str) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        let mut worker = self.worker(label)?;
        if !worker.output.cancel_requested {
            return Ok(worker);
        }
        clear_cancellation_request(&mut worker);
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        Ok(worker)
    }

    pub fn cancel_worker(&mut self, label: &str) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        self.cancel_worker_with_held_lock(label)
    }

    pub fn cancel_worker_with_held_lock(&mut self, label: &str) -> Result<WorkerRecord> {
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
        clear_cancellation_request(&mut worker);
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        if old_status != WorkerStatus::Cancelled {
            self.append_event_with_held_lock(ControlPlaneEvent::WorkerStatusChanged {
                worker: worker.id,
                from: old_status,
                to: WorkerStatus::Cancelled,
            })?;
            self.append_event_with_held_lock(ControlPlaneEvent::WorkerCompleted {
                worker: worker.id,
                success: false,
                error: Some("cancelled".into()),
            })?;
        }
        Ok(worker)
    }
}

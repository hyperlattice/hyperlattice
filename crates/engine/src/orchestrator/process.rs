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
            if cursor.session_id != Some(session) {
                cursor.native_session_id = None;
            }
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
            if native_id.is_some() || cursor.session_id != Some(resume_session) {
                cursor.native_session_id = native_id;
            }
            cursor.session_id = Some(resume_session);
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
                AgentEvent::QuestionResolved { .. } => {
                    cursor.waiting_for_input = false;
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
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    let length = file.metadata()?.len();
    if length < cursor.stdout_offset {
        cursor.stdout_offset = 0;
    }
    let start = cursor.stdout_offset;
    if length == start {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(start))?;
    // A producer can append during the poll, including half a UTF-8 character.
    // Only commit complete records from the sampled range.
    let mut reader = BufReader::new(file.take(length - start));
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if line.last() != Some(&b'\n') {
            break;
        }
        cursor.stdout_offset += read as u64;
        if let Ok(parsed) = serde_json::from_slice::<HeadlessLine>(&line) {
            apply_headless_line(cursor, parsed);
        }
    }
    Ok(cursor.stdout_offset - start)
}

pub fn scan_stderr(path: &Path, cursor: &mut OutputCursor) -> Result<u64> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error.into()),
    };
    // Sample one end position. Appends after this point belong to the next poll.
    let end = file.metadata()?.len();
    let delta = end.checked_sub(cursor.stderr_offset).unwrap_or(end);
    if delta != 0 && cursor.last_error.is_none() {
        let mut tail = [0; 4096];
        let len = delta.min(tail.len() as u64);
        file.seek(SeekFrom::Start(end - len))?;
        if let Err(error) = file.read_exact(&mut tail[..len as usize]) {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                // A concurrent truncation invalidated the sample. Retry the new
                // log from the beginning on the next poll.
                cursor.stderr_offset = 0;
                return Ok(0);
            }
            return Err(error.into());
        }
        let text = String::from_utf8_lossy(&tail[..len as usize]);
        if let Some(last) = text.lines().rfind(|line| !line.trim().is_empty()) {
            cursor.last_error = Some(last.chars().take(500).collect());
        }
    }
    cursor.stderr_offset = end;
    Ok(delta)
}

fn scan_process_output(worker: &mut WorkerRecord) -> Result<u64> {
    let Some(process) = &worker.process else {
        return Ok(0);
    };
    let scanned = scan_headless_output(&process.stdout, &mut worker.output)?;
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
    Ok(scanned)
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
    rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)
}

#[cfg(unix)]
pub fn pid_alive(pid: u32) -> bool {
    let Some(pid) = pid_raw(pid) else {
        return false;
    };
    // A zombie still has a PID until its parent reaps it, but cannot do work.
    #[cfg(target_os = "linux")]
    if let Ok(stat) = std::fs::read(format!("/proc/{}/stat", pid.as_raw_nonzero()))
        && let Some(end) = stat.iter().rposition(|&byte| byte == b')')
        && matches!(stat.get(end + 2), Some(b'Z' | b'X'))
    {
        return false;
    }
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
    if lines == 0 {
        return Ok(Vec::new());
    }
    match File::open(path) {
        Ok(file) => Ok(read_tail_bounded(file, lines, u64::MAX)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// Read whole lines within the byte limit, including an unterminated final line.
pub fn read_tail_bounded(
    mut file: File,
    lines: usize,
    max_bytes: u64,
) -> std::io::Result<Vec<String>> {
    if lines == 0 || max_bytes == 0 {
        return Ok(Vec::new());
    }
    let length = file.metadata()?.len();
    // Inspect one preceding byte to distinguish a complete first line from a fragment.
    let floor = length.saturating_sub(max_bytes).saturating_sub(1);
    let mut position = length;
    let mut remaining = lines;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 8192];
    while position > floor {
        let count = (position - floor).min(chunk.len() as u64) as usize;
        position -= count as u64;
        file.seek(SeekFrom::Start(position))?;
        file.read_exact(&mut chunk[..count])?;
        for &byte in chunk[..count].iter().rev() {
            if byte == b'\n' && !bytes.is_empty() {
                remaining -= 1;
                if remaining == 0 {
                    break;
                }
            }
            bytes.push(byte);
        }
        if remaining == 0 {
            break;
        }
    }
    if length > max_bytes && remaining > 0 {
        // The oldest line crossed the byte limit.
        bytes.truncate(bytes.iter().rposition(|&byte| byte == b'\n').unwrap_or(0));
    }
    bytes.reverse();
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .map(str::to_owned)
        .collect())
}

impl OrchestratorStore {
    fn refresh_worker_record(&mut self, mut worker: WorkerRecord) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        worker = self.read_worker_cached(worker.id)?;
        self.reconcile_launch_reservation(&worker)?;
        let mut output_bytes = scan_process_output(&mut worker)?;
        if worker.process.as_ref().is_some_and(|process| {
            !pid_alive(process.pid)
                && worker.output.result_success.is_none()
                && worker.output.result_error.is_none()
        }) {
            output_bytes += scan_process_output(&mut worker)?;
        }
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

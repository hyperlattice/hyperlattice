use super::io::{RunLock, lock_file, secure_file, write_json};
use super::*;
use super::{invalid, validate_label, write_current_run};
use chrono::Utc;
use sha2::Digest as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::PathBuf;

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

    pub fn lock(&self) -> Result<RunLock> {
        lock_file(&self.root.join("run.lock"))
    }

    fn save_run(&self) -> Result<()> {
        write_json(&self.root.join("run.json"), &self.run)
    }

    pub(super) fn worker_path(&self, worker: WorkerId) -> PathBuf {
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

    pub(super) fn read_worker_cached(&self, worker: WorkerId) -> Result<WorkerRecord> {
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
        self.append_event_with_held_lock(event)
    }

    pub fn append_event_with_held_lock(
        &mut self,
        event: ControlPlaneEvent,
    ) -> Result<EventEnvelope> {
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

    pub fn events_since_from_offset(
        &self,
        since: u64,
        offset: u64,
        limit: usize,
    ) -> Result<(Vec<EventEnvelope>, u64, bool)> {
        let path = self.root.join("events.jsonl");
        if limit == 0 {
            return Ok((Vec::new(), offset, false));
        }
        let length = match path.metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((Vec::new(), offset, false));
            }
            Err(error) => return Err(error.into()),
        };
        if length == offset {
            return Ok((Vec::new(), offset, false));
        }
        let mut file = File::open(&path)?;
        let start = if length < offset { 0 } else { offset };
        file.seek(SeekFrom::Start(start))?;
        let mut reader = BufReader::new(file);
        let mut position = start;
        let mut included_end = start;
        let mut events = Vec::new();
        let mut has_more = false;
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
            position += read;
            if line.trim().is_empty() {
                included_end = position;
                continue;
            }
            let event: EventEnvelope = serde_json::from_str(&line)?;
            if event.sequence <= since {
                included_end = position;
                continue;
            }
            if events.len() == limit {
                has_more = true;
                break;
            }
            events.push(event);
            included_end = position;
        }
        Ok((events, included_end, has_more))
    }
}

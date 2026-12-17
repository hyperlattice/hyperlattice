use super::io::{RunLock, lock_file, secure_file, write_json};
use super::*;
use super::{invalid, validate_label, write_current_run};
use chrono::Utc;
use sha2::Digest as _;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;

pub struct NewWorker {
    pub label: WorkerLabel,
    pub driver: WorkerDriver,
    pub owns: Vec<String>,
    pub cwd: PathBuf,
    pub worktree: bool,
    pub branch: Option<String>,
    pub placement: Option<WorkerPlacement>,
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

    pub(super) fn lock(&self) -> Result<RunLock> {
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
        self.add_worker_with_placement(NewWorker {
            label,
            driver,
            owns,
            cwd,
            worktree,
            branch,
            placement: None,
        })
    }

    pub fn add_worker_with_placement(&mut self, new_worker: NewWorker) -> Result<WorkerRecord> {
        validate_label(&new_worker.label.0)?;
        let _lock = self.lock()?;
        if self.find_worker_unlocked(&new_worker.label.0)?.is_some() {
            return Err(invalid(format!(
                "worker label {:?} already exists",
                new_worker.label
            )));
        }
        let now = Utc::now();
        let label = new_worker.label.clone();
        let worker = WorkerRecord {
            id: worker_id_for(self.run.id, &new_worker.label.0),
            run: self.run.id,
            label: label.clone(),
            driver: new_worker.driver,
            status: WorkerStatus::Idle,
            owns: new_worker.owns,
            cwd: new_worker.cwd,
            worktree: new_worker.worktree,
            branch: new_worker.branch,
            placement: new_worker.placement,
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

    pub fn update_worker(
        &mut self,
        label: &str,
        update: impl FnOnce(&mut WorkerRecord) -> Result<()>,
    ) -> Result<WorkerRecord> {
        let _lock = self.lock()?;
        let mut worker = self
            .find_worker_unlocked(label)?
            .ok_or_else(|| invalid(format!("no worker matches {label:?}")))?;
        update(&mut worker)?;
        worker.updated_at = Utc::now();
        self.save_worker(&worker)?;
        Ok(worker)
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
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        secure_file(&file)?;
        let length = file.metadata()?.len();
        let cached = *self.event_sequence_cache.borrow();
        let mut needs_newline = false;
        let sequence = if let Some((cached_length, next)) = cached
            && cached_length == length
        {
            next
        } else if length == 0 {
            1
        } else {
            // A valid final JSON record need not have a trailing newline.
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            file.read_exact(&mut last)?;
            needs_newline = last[0] != b'\n';
            let recent = read_tail(&path, 8)?;
            let last_sequence = match recent.iter().rfind(|line| !line.trim().is_empty()) {
                Some(line) => serde_json::from_str::<EventEnvelope>(line)?.sequence,
                // Do not restart numbering after a run of blank lines.
                None => self.events()?.last().map_or(0, |event| event.sequence),
            };
            last_sequence
                .checked_add(1)
                .ok_or_else(|| invalid("event sequence exhausted"))?
        };
        let envelope = EventEnvelope {
            sequence,
            run: self.run.id,
            at: Utc::now(),
            event,
        };
        let mut encoded = Vec::new();
        if needs_newline {
            encoded.push(b'\n');
        }
        serde_json::to_writer(&mut encoded, &envelope)?;
        encoded.push(b'\n');
        file.write_all(&encoded)?;
        *self.event_sequence_cache.borrow_mut() = sequence
            .checked_add(1)
            .map(|next| (length + encoded.len() as u64, next));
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
}

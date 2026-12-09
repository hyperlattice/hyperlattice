//! Mode-driven orchestrator benchmark fixture and operations.
//! The Python benchmark harness compares these modes as separate processes so
//! elapsed time and peak RSS are not contaminated by the comparator.

use chrono::Utc;
use hl_core::{WorkerLabel, WorkerProvider};
use hl_engine::orchestrator::{
    OrchestrationRunId, OrchestratorStore, OutputCursor, WorkerRecord, WorkerStatus,
    scan_headless_output, worker_id_for,
};
use sha2::{Digest, Sha256};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn main() {
    let result = run();
    match result {
        Ok(report) => println!("{report}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<String, String> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "help".into());
    let root = PathBuf::from(
        args.next()
            .unwrap_or_else(|| "/tmp/orchestrator-perf".into()),
    );
    match mode.as_str() {
        "setup" => setup(
            &root,
            arg_usize(&mut args, 2_000),
            arg_usize(&mut args, 10_000),
            arg_usize(&mut args, 64),
        ),
        "lookup-scan" => lookup_scan(&root, &arg_string(&mut args, "worker-019999"), arg_usize(&mut args, 10)),
        "lookup-indexed" => lookup_indexed(&root, &arg_string(&mut args, "worker-019999"), arg_usize(&mut args, 10)),
        "events-scan-empty" => events_scan_empty(&root, arg_usize(&mut args, 20)),
        "events-indexed-empty" => events_indexed_empty(&root, arg_usize(&mut args, 20)),
        "events-scan-tail" => events_scan_tail(&root, arg_usize(&mut args, 100)),
        "events-indexed-tail" => events_indexed_tail(&root, arg_usize(&mut args, 100)),
        "output-naive-polls" => output_naive_polls(&root, arg_usize(&mut args, 20)),
        "output-indexed-polls" => output_indexed_polls(&root, arg_usize(&mut args, 20)),
        _ => Err("usage: orchestrator_perf <setup|lookup-scan|lookup-indexed|events-scan-empty|events-indexed-empty|events-scan-tail|events-indexed-tail|output-naive-polls|output-indexed-polls> <dir> [args]".into()),
    }
}

fn arg_usize(args: &mut impl Iterator<Item = String>, default: usize) -> usize {
    args.next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn arg_string(args: &mut impl Iterator<Item = String>, default: &str) -> String {
    args.next().unwrap_or_else(|| default.into())
}

fn update_digest(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn finish_digest(hasher: Sha256) -> String {
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn make_worker(index: usize, run: OrchestrationRunId) -> WorkerRecord {
    let now = Utc::now();
    WorkerRecord {
        id: worker_id_for(run, &format!("worker-{index:06}")),
        run,
        label: WorkerLabel::new(format!("worker-{index:06}")),
        driver: hl_engine::orchestrator::structured_driver(
            WorkerProvider::Hyperlattice,
            None,
            None,
            None,
        ),
        status: WorkerStatus::Idle,
        owns: Vec::new(),
        cwd: PathBuf::from("/tmp"),
        worktree: false,
        branch: None,
        created_at: now,
        updated_at: now,
        turn: 0,
        process: None,
        output: OutputCursor::default(),
        error: None,
    }
}

fn setup(root: &Path, workers: usize, events: usize, output_mb: usize) -> Result<String, String> {
    if root.exists() {
        std::fs::remove_dir_all(root).map_err(|error| error.to_string())?;
    }
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let mut store =
        OrchestratorStore::init(root, Some("bench".into()), None, PathBuf::from("/tmp"))
            .map_err(|error| error.to_string())?;
    for index in 0..workers {
        store
            .save_worker(&make_worker(index, store.run().id))
            .map_err(|error| error.to_string())?;
    }
    for _ in 0..events {
        store
            .append_event(hl_engine::orchestrator::ControlPlaneEvent::ContextUpdated {
                key: "benchmark".into(),
            })
            .map_err(|error| error.to_string())?;
    }
    std::fs::write(root.join("run-id"), store.run().id.to_string())
        .map_err(|error| error.to_string())?;

    let output = root.join("output-template.ndjson");
    let mut file = std::fs::File::create(&output).map_err(|error| error.to_string())?;
    let session = hl_core::SessionId::random();
    writeln!(
        file,
        "{{\"type\":\"turn_started\",\"session\":\"{session}\",\"worktree\":false,\"branch\":\"main\",\"cwd\":\"/tmp\",\"parent\":null}}"
    )
    .map_err(|error| error.to_string())?;
    let payload = "x".repeat(512);
    let target_bytes = output_mb * 1024 * 1024;
    let mut written = 0_usize;
    while written < target_bytes {
        let line = format!(
            "{{\"type\":\"agent\",\"session\":\"{session}\",\"event\":{{\"TextDelta\":\"{payload}\"}}}}\n"
        );
        written += line.len();
        file.write_all(line.as_bytes())
            .map_err(|error| error.to_string())?;
    }
    std::fs::write(root.join("session-id"), session.to_string())
        .map_err(|error| error.to_string())?;
    Ok(format!(
        "setup workers={workers} events={events} output_bytes={written} run={}",
        store.run().id
    ))
}

fn open_store(root: &Path) -> Result<OrchestratorStore, String> {
    let run = std::fs::read_to_string(root.join("run-id")).map_err(|error| error.to_string())?;
    let run = OrchestrationRunId::from_u128(
        uuid::Uuid::parse_str(run.trim())
            .map_err(|error| error.to_string())?
            .as_u128(),
    );
    OrchestratorStore::open(root, run).map_err(|error| error.to_string())
}

fn naive_lookup_once(store: &OrchestratorStore, label: &str) -> Result<usize, String> {
    let mut paths = std::fs::read_dir(store.root().join("workers"))
        .map_err(|error| error.to_string())?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| error.to_string())?;
    paths.sort();
    for path in paths {
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let worker: WorkerRecord =
            serde_json::from_slice(&std::fs::read(&path).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        if &*worker.label.0 == label {
            return Ok(worker.label.0.len());
        }
    }
    Err(format!("missing {label}"))
}

fn lookup_scan(root: &Path, label: &str, repeats: usize) -> Result<String, String> {
    let store = open_store(root)?;
    let started = Instant::now();
    let mut bytes = 0_usize;
    let mut digest = Sha256::new();
    for _ in 0..repeats {
        let len = naive_lookup_once(&store, label)?;
        update_digest(&mut digest, label.as_bytes());
        bytes += len;
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(report("lookup_scan", repeats, bytes, &hash, elapsed))
}

fn lookup_indexed(root: &Path, label: &str, repeats: usize) -> Result<String, String> {
    let store = open_store(root)?;
    let started = Instant::now();
    let mut bytes = 0_usize;
    let mut digest = Sha256::new();
    for _ in 0..repeats {
        let worker = store.worker(label).map_err(|error| error.to_string())?;
        update_digest(&mut digest, worker.label.0.as_bytes());
        bytes += worker.label.0.len();
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(report("lookup_indexed", repeats, bytes, &hash, elapsed))
}

fn report(
    mode: &str,
    operations: usize,
    bytes: usize,
    hash: &str,
    elapsed: std::time::Duration,
) -> String {
    format!(
        "{mode} operations={operations} bytes={bytes} hash={hash} total_ms={:.3} per_operation_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / operations.max(1) as f64
    )
}

fn latest_sequence(store: &OrchestratorStore) -> Result<u64, String> {
    Ok(store
        .events_tail(1)
        .map_err(|error| error.to_string())?
        .first()
        .map(|event| event.sequence)
        .unwrap_or(0))
}

fn events_scan_empty(root: &Path, repeats: usize) -> Result<String, String> {
    let store = open_store(root)?;
    let latest = latest_sequence(&store)?;
    let started = Instant::now();
    let mut digest = Sha256::new();
    for _ in 0..repeats {
        let unread = store
            .events()
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|event| event.sequence > latest)
            .count();
        assert_eq!(unread, 0);
        update_digest(&mut digest, &unread.to_le_bytes());
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(report("events_scan_empty", repeats, 0, &hash, elapsed))
}

fn events_indexed_empty(root: &Path, repeats: usize) -> Result<String, String> {
    let store = open_store(root)?;
    let latest = latest_sequence(&store)?;
    let offset = root
        .join(store.run().id.to_string())
        .join("events.jsonl")
        .metadata()
        .map_err(|error| error.to_string())?
        .len();
    let started = Instant::now();
    let mut digest = Sha256::new();
    for _ in 0..repeats {
        let (events, next, has_more) = store
            .events_since_from_offset(latest, offset, 100)
            .map_err(|error| error.to_string())?;
        assert!(events.is_empty() && next == offset && !has_more);
        update_digest(&mut digest, &events.len().to_le_bytes());
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(report("events_indexed_empty", repeats, 0, &hash, elapsed))
}

fn digest_events(events: &[hl_engine::orchestrator::EventEnvelope], hasher: &mut Sha256) -> usize {
    let mut bytes = 0;
    for event in events {
        update_digest(hasher, &event.sequence.to_le_bytes());
        bytes += std::mem::size_of_val(&event.sequence);
    }
    bytes
}

fn events_scan_tail(root: &Path, tail: usize) -> Result<String, String> {
    let store = open_store(root)?;
    let started = Instant::now();
    let events = store.events().map_err(|error| error.to_string())?;
    let events = events
        .iter()
        .skip(events.len().saturating_sub(tail))
        .cloned()
        .collect::<Vec<_>>();
    let mut digest = Sha256::new();
    let bytes = digest_events(&events, &mut digest);
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(report("events_scan_tail", 1, bytes, &hash, elapsed))
}

fn events_indexed_tail(root: &Path, tail: usize) -> Result<String, String> {
    let store = open_store(root)?;
    let started = Instant::now();
    let events = store.events_tail(tail).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let bytes = digest_events(&events, &mut digest);
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(report("events_indexed_tail", 1, bytes, &hash, elapsed))
}

fn append_output_line(path: &Path, session: &str, index: usize) -> Result<(), String> {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    writeln!(
        file,
        "{{\"type\":\"agent\",\"session\":\"{session}\",\"event\":{{\"TextDelta\":\"poll-{index}\"}}}}"
    )
    .map_err(|error| error.to_string())
}

#[derive(Default)]
struct NaiveStats {
    events: u64,
    text_bytes: u64,
}

fn naive_scan_output(path: &Path) -> Result<NaiveStats, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let mut stats = NaiveStats::default();
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if value.get("type").and_then(|kind| kind.as_str()) == Some("agent") {
            stats.events += 1;
            if let Some(text) = value
                .get("event")
                .and_then(|event| event.get("TextDelta"))
                .and_then(|text| text.as_str())
            {
                stats.text_bytes += text.len() as u64;
            }
        }
    }
    Ok(stats)
}

fn output_naive_polls(root: &Path, polls: usize) -> Result<String, String> {
    let path = root.join("output.ndjson");
    let session =
        std::fs::read_to_string(root.join("session-id")).map_err(|error| error.to_string())?;
    let session = session.trim();
    let started = Instant::now();
    let mut stats = NaiveStats::default();
    for index in 0..polls {
        append_output_line(&path, session, index)?;
        stats = naive_scan_output(&path)?;
    }
    let elapsed = started.elapsed();
    let mut digest = Sha256::new();
    update_digest(&mut digest, &stats.events.to_le_bytes());
    update_digest(&mut digest, &stats.text_bytes.to_le_bytes());
    let hash = finish_digest(digest);
    Ok(report(
        "output_naive_polls",
        polls,
        (stats.events + stats.text_bytes) as usize,
        &hash,
        elapsed,
    ))
}

fn output_indexed_polls(root: &Path, polls: usize) -> Result<String, String> {
    let path = root.join("output.ndjson");
    let session =
        std::fs::read_to_string(root.join("session-id")).map_err(|error| error.to_string())?;
    let session = session.trim();
    let mut cursor = OutputCursor::default();
    let started = Instant::now();
    for index in 0..polls {
        append_output_line(&path, session, index)?;
        scan_headless_output(&path, &mut cursor).map_err(|error| error.to_string())?;
    }
    let elapsed = started.elapsed();
    let mut digest = Sha256::new();
    update_digest(&mut digest, &cursor.event_count.to_le_bytes());
    update_digest(&mut digest, &cursor.text_bytes.to_le_bytes());
    let hash = finish_digest(digest);
    Ok(report(
        "output_indexed_polls",
        polls,
        (cursor.event_count + cursor.text_bytes) as usize,
        &hash,
        elapsed,
    ))
}

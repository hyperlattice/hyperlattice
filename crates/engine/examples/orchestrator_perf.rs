use chrono::Utc;
use hl_core::{WorkerLabel, WorkerProvider};
use hl_engine::orchestrator::{
    OrchestratorStore, OutputCursor, WorkerRecord, WorkerStatus, scan_headless_output,
    worker_id_for,
};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

fn current_rss_bytes() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(value) = line.strip_prefix("VmRSS:") {
            let kb = value
                .split_whitespace()
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or_default();
            return kb * 1024;
        }
    }
    0
}

fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn make_worker(index: usize, run: hl_engine::orchestrator::OrchestrationRunId) -> WorkerRecord {
    let now = Utc::now();
    WorkerRecord {
        id: worker_id_for(run, &format!("worker-{index:05}")),
        run,
        label: WorkerLabel::new(format!("worker-{index:05}")),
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

fn naive_lookup(store: &OrchestratorStore, label: &str) -> Option<usize> {
    for entry in std::fs::read_dir(store.root().join("workers")).ok()? {
        let path = entry.ok()?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        let worker: WorkerRecord = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        if &*worker.label.0 == label {
            return Some(worker.label.0.len());
        }
    }
    None
}

fn naive_rescan(path: &std::path::Path) -> (usize, u64, u64) {
    let text = std::fs::read_to_string(path).unwrap();
    let mut lines = 0_usize;
    let mut bytes = 0_u64;
    for line in text.lines() {
        if serde_json::from_str::<serde_json::Value>(line).is_ok() {
            lines += 1;
            bytes += line.len() as u64;
        }
    }
    let rss_while_resident = current_rss_bytes();
    (lines, bytes, rss_while_resident)
}

fn main() {
    let workers = std::env::args()
        .nth(1)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(2_000);
    let output_mb = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(64);
    let temporary = tempfile::tempdir().unwrap();
    let store = OrchestratorStore::init(
        temporary.path(),
        Some("bench".into()),
        None,
        PathBuf::from("/tmp"),
    )
    .unwrap();
    for index in 0..workers {
        store
            .save_worker(&make_worker(index, store.run().id))
            .unwrap();
    }
    std::fs::remove_file(store.root().join("by-label").join(".complete")).unwrap();
    let mut store = OrchestratorStore::open(temporary.path(), store.run().id).unwrap();

    let label = format!("worker-{:05}", workers - 1);
    let started = Instant::now();
    assert_eq!(naive_lookup(&store, &label), Some(label.len()));
    let lookup_once = started.elapsed();
    println!("worker_lookup_scan_once\t{lookup_once:?}\tworkers={workers}");
    let started = Instant::now();
    assert_eq!(&*store.worker(&label).unwrap().label.0, label);
    let lookup_indexed = started.elapsed();
    println!("worker_lookup_indexed_once\t{lookup_indexed:?}\tworkers={workers}");
    let started = Instant::now();
    for _ in 0..100 {
        assert_eq!(&*store.worker(&label).unwrap().label.0, label);
    }
    let lookup_cached = started.elapsed() / 100;
    println!("worker_lookup_cached_once\t{lookup_cached:?}\tworkers={workers}");
    println!(
        "speedup_worker_lookup\t{:.1}x",
        lookup_once.as_secs_f64() / lookup_indexed.as_secs_f64().max(0.000001)
    );
    println!(
        "speedup_worker_lookup_cached\t{:.1}x",
        lookup_once.as_secs_f64() / lookup_cached.as_secs_f64().max(0.000001)
    );

    let started = Instant::now();
    for _ in 0..10_000 {
        store
            .append_event(hl_engine::orchestrator::ControlPlaneEvent::ContextUpdated {
                key: "benchmark".into(),
            })
            .unwrap();
    }
    let event_append = started.elapsed() / 10_000;
    println!("event_append_once\t{event_append:?}");

    let latest_sequence = store.events_tail(1).unwrap()[0].sequence;
    let journal_offset = store.root().join("events.jsonl").metadata().unwrap().len();
    let started = Instant::now();
    for _ in 0..100 {
        let unread = store
            .events_tail(100)
            .unwrap()
            .into_iter()
            .filter(|event| event.sequence > latest_sequence)
            .count();
        assert_eq!(unread, 0);
    }
    let tail_empty_poll = started.elapsed() / 100;
    let started = Instant::now();
    for _ in 0..1000 {
        let (events, offset, has_more) = store
            .events_since_from_offset(latest_sequence, journal_offset, 100)
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(offset, journal_offset);
        assert!(!has_more);
    }
    let indexed_empty_poll = started.elapsed() / 1000;
    println!("event_empty_poll_tail_once\t{tail_empty_poll:?}");
    println!("event_empty_poll_indexed_once\t{indexed_empty_poll:?}");
    println!(
        "speedup_event_empty_poll\t{:.1}x",
        tail_empty_poll.as_secs_f64() / indexed_empty_poll.as_secs_f64().max(0.000001)
    );

    let started = Instant::now();
    for _ in 0..20 {
        let mut batch = 100_usize;
        loop {
            let batch_events = store.events_tail(batch).unwrap();
            let covers_since = batch_events.first().is_none_or(|event| event.sequence <= 2);
            if covers_since || batch_events.len() < batch {
                break;
            }
            batch *= 2;
        }
    }
    let tail_catchup_poll = started.elapsed() / 20;
    let started = Instant::now();
    for _ in 0..1000 {
        let (events, _, has_more) = store.events_since_from_offset(1, 0, 100).unwrap();
        assert_eq!(events.len(), 100);
        assert!(has_more);
    }
    let indexed_catchup_poll = started.elapsed() / 1000;
    println!("event_catchup_tail_once\t{tail_catchup_poll:?}");
    println!("event_catchup_indexed_once\t{indexed_catchup_poll:?}");
    println!(
        "speedup_event_catchup_poll\t{:.1}x",
        tail_catchup_poll.as_secs_f64() / indexed_catchup_poll.as_secs_f64().max(0.000001)
    );
    println!("event_catchup_materialized_events\t10000 -> 100 (100x less)");

    let output = temporary.path().join("output.ndjson");
    let mut file = std::fs::File::create(&output).unwrap();
    let session = hl_core::SessionId::random();
    writeln!(
        file,
        "{{\"type\":\"turn_started\",\"session\":\"{session}\",\"worktree\":false,\"branch\":\"main\",\"cwd\":\"/tmp\",\"parent\":null}}"
    )
    .unwrap();
    let payload = "x".repeat(512);
    let target_bytes = output_mb * 1024 * 1024;
    let mut written = 0_usize;
    while written < target_bytes {
        let line = format!(
            "{{\"type\":\"agent\",\"session\":\"{session}\",\"event\":{{\"TextDelta\":\"{payload}\"}}}}\n"
        );
        written += line.len();
        file.write_all(line.as_bytes()).unwrap();
    }
    drop(file);

    let mut cursor = OutputCursor::default();
    let rss_before_index = current_rss_bytes();
    let started = Instant::now();
    scan_headless_output(&output, &mut cursor).unwrap();
    let initial_index = started.elapsed();
    let rss_after_index = current_rss_bytes();
    println!(
        "output_index_initial\t{initial_index:?}\trss_mib={:.2}\trss_delta_mib={:.2}",
        mib(rss_after_index),
        mib(rss_after_index.saturating_sub(rss_before_index))
    );

    std::fs::OpenOptions::new()
        .append(true)
        .open(&output)
        .unwrap()
        .write_all(
            format!(
                "{{\"type\":\"result\",\"success\":true,\"response\":\"done\",\"session\":\"{session}\",\"error\":null,\"usage\":null}}\n"
            )
            .as_bytes(),
        )
        .unwrap();

    let started = Instant::now();
    scan_headless_output(&output, &mut cursor).unwrap();
    let incremental_update = started.elapsed();
    let rss_incremental = current_rss_bytes();
    println!(
        "output_index_incremental\t{incremental_update:?}\trss_mib={:.2}",
        mib(rss_incremental)
    );

    let rss_before_naive = current_rss_bytes();
    let started = Instant::now();
    let (lines, bytes, rss_naive_resident) = naive_rescan(&output);
    let naive_update = started.elapsed();
    println!(
        "output_full_rescan\t{naive_update:?}\trss_mib={:.2}\trss_delta_mib={:.2}\tlines={lines}\tbytes={bytes}",
        mib(rss_naive_resident),
        mib(rss_naive_resident.saturating_sub(rss_before_naive)),
    );

    let incremental_rate =
        naive_update.as_secs_f64() / incremental_update.as_secs_f64().max(0.000001);
    println!("speedup_full_rescan_vs_incremental\t{incremental_rate:.1}x");
    let naive_bytes = rss_naive_resident.saturating_sub(rss_before_naive).max(1);
    println!(
        "memory_reduction_full_rescan_vs_indexed\t>{:.1}x (conservative 8KiB buffered-reader bound)",
        naive_bytes as f64 / 8192.0
    );
}

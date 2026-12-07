use chrono::Utc;
use hl_core::OrchestrationRunId;
use hl_engine::context::{ContextStore, Result};
use rusqlite::params;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn measure<T>(operation: impl FnOnce() -> Result<T>) -> (Duration, T) {
    let started = Instant::now();
    let value = operation().unwrap();
    (started.elapsed(), std::hint::black_box(value))
}

fn peak_rss_bytes() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap();
    let kb: usize = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    kb * 1024
}

fn populate(db: &Path, entries: usize, key_bytes: usize) -> OrchestrationRunId {
    let run = {
        let mut store = ContextStore::open(db).unwrap();
        store
            .create_run(
                Some("list-bench"),
                Some("benchmark prefix-filtered lists"),
                None,
            )
            .unwrap()
    };
    println!("populating {entries} entries with {key_bytes}-byte keys...");
    let populate = Instant::now();
    let padding = "k".repeat(key_bytes);
    let now = Utc::now().to_rfc3339();
    let mut connection = rusqlite::Connection::open(db).unwrap();
    let transaction = connection.transaction().unwrap();
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO context_entries (run_id, key, value, value_preview, author_worker, version, updated_at)
                 VALUES (?1, ?2, 'value', 'value', 'bench-worker', 1, ?4)",
            )
            .unwrap();
        for index in 0..entries {
            insert
                .execute(params![
                    run.to_string(),
                    format!("artifact/{index:08}-{padding}"),
                    "value",
                    now,
                ])
                .unwrap();
        }
    }
    transaction.commit().unwrap();
    println!("populated in {:?}", populate.elapsed());
    run
}

fn measure_child(
    mode: &str,
    db: &Path,
    run: OrchestrationRunId,
    rounds: usize,
) -> (Duration, usize) {
    let store = ContextStore::open(db).unwrap();
    let mut total = Duration::ZERO;
    for _ in 0..rounds {
        let (elapsed, count) = measure(|| {
            let prefix = "artifact/00065535";
            if mode == "legacy" {
                store.entry_summaries(run).map(|entries| {
                    entries
                        .iter()
                        .filter(|entry| entry.key.starts_with(prefix))
                        .count()
                })
            } else {
                store
                    .entry_summaries_with_prefix(run, prefix)
                    .map(|entries| entries.len())
            }
        });
        assert!(count > 0);
        total += elapsed;
    }
    (total, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let mode = &args[2];
    let db = Path::new(&args[3]);
    let run = args[4].parse().unwrap();
    let rounds = args[5].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, run, rounds);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let entries = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(2048);
    let key_bytes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(4096);
    let rounds = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(8);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.db");
    let run = populate(&db, entries, key_bytes);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for mode in ["legacy", "optimized"] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
            .arg(run.to_string())
            .arg(rounds.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let line = stdout.lines().last().unwrap();
        let (elapsed, rss) = line.split_once(',').unwrap();
        results.push((
            mode,
            elapsed.parse::<f64>().unwrap(),
            rss.parse::<usize>().unwrap(),
        ));
    }
    let legacy = results[0];
    let optimized = results[1];
    println!("implementation,total_ms,avg_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in results {
        println!("{mode},{elapsed:.3},{:.3},{rss}", elapsed / rounds as f64);
    }
    println!("speedup,{:.1}x", legacy.1 / optimized.1.max(0.000001));
    println!(
        "memory_reduction,{:.1}x",
        legacy.2 as f64 / optimized.2.max(1) as f64
    );
}

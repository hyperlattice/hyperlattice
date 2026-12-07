use hl_core::OrchestrationRunId;
use hl_engine::context::{ContextStore, Result};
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

fn populate(db: &Path, entries: usize, payload_bytes: usize) -> OrchestrationRunId {
    let mut store = ContextStore::open(db).unwrap();
    let run = store
        .create_run(
            Some("list-bench"),
            Some("benchmark metadata-only lists"),
            None,
        )
        .unwrap();
    println!("populating {entries} entries with {payload_bytes}-byte values...");
    let populate = Instant::now();
    let payload = "x".repeat(payload_bytes);
    for index in 0..entries {
        store
            .set_entry(
                run,
                &format!("key-{index:08}"),
                &format!("value-{index}-{}", payload),
                Some("bench-worker"),
            )
            .unwrap();
    }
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
            if mode == "legacy" {
                store.entries(run).map(|entries| entries.len())
            } else {
                store.entry_summaries(run).map(|entries| entries.len())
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
    let payload_bytes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256 * 1024);
    let rounds = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(8);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.db");
    let run = populate(&db, entries, payload_bytes);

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

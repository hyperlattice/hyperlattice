use chrono::Utc;
use hl_core::{OrchestrationRunId, OwnershipRecord};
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

fn legacy_ownership_preamble(
    store: &ContextStore,
    run: OrchestrationRunId,
    worker: &str,
    max_bytes: usize,
) -> Result<String> {
    let mut preamble = String::new();
    let ownership = store.ownership(run)?;
    if let Some(record) = ownership.iter().find(|record| record.worker == worker) {
        preamble.push_str("Owned paths:\n");
        for glob in record.globs.iter().take(16) {
            preamble.push_str(&format!("- {}\n", glob));
        }
        if let Some(branch) = &record.branch {
            preamble.push_str(&format!("Branch: {}\n", branch));
        }
    }
    if preamble.len() > max_bytes {
        preamble.truncate(max_bytes);
    }
    Ok(preamble)
}

fn optimized_ownership_preamble(
    store: &ContextStore,
    run: OrchestrationRunId,
    worker: &str,
    max_bytes: usize,
) -> Result<String> {
    store.render_preamble(run, Some(worker), max_bytes)
}

fn populate(
    db: &Path,
    workers: usize,
    globs_per_worker: usize,
    glob_bytes: usize,
) -> OrchestrationRunId {
    let mut store = ContextStore::open(db).unwrap();
    let run = store
        .create_run(
            Some("ownership-bench"),
            Some("benchmark ownership preambles"),
            None,
        )
        .unwrap();
    println!("populating {workers} workers with {globs_per_worker} globs of {glob_bytes} bytes...");
    let populate = Instant::now();
    for worker_index in 0..workers {
        let suffix = "x".repeat(glob_bytes);
        let globs = (0..globs_per_worker)
            .map(|glob_index| format!("crates/w{worker_index}/g{glob_index}-{suffix}"))
            .collect();
        store
            .set_ownership(
                run,
                &OwnershipRecord {
                    worker: format!("worker-{worker_index}"),
                    worktree_path: Some(format!("/tmp/worker-{worker_index}")),
                    branch: Some("bench".into()),
                    globs,
                    updated_at: Utc::now(),
                },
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
    workers: usize,
    rounds: usize,
) -> (Duration, usize) {
    let store = ContextStore::open(db).unwrap();
    let target = format!("worker-{}", workers - 1);
    let mut total = Duration::ZERO;
    for _ in 0..rounds {
        let (elapsed, preamble) = measure(|| {
            if mode == "legacy" {
                legacy_ownership_preamble(&store, run, &target, 4096)
            } else {
                optimized_ownership_preamble(&store, run, &target, 4096)
            }
        });
        assert!(preamble.len() <= 4096);
        assert!(preamble.contains("Owned paths:"));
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
    let workers = args[5].parse().unwrap();
    let rounds = args[6].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, run, workers, rounds);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let workers = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256);
    let globs_per_worker = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(8192);
    let glob_bytes = std::env::args()
        .nth(3)
        .and_then(|value| value.parse().ok())
        .unwrap_or(256);
    let rounds = std::env::args()
        .nth(4)
        .and_then(|value| value.parse().ok())
        .unwrap_or(8);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.db");
    let run = populate(&db, workers, globs_per_worker, glob_bytes);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for mode in ["legacy", "optimized"] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
            .arg(run.to_string())
            .arg(workers.to_string())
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

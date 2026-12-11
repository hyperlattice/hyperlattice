use hl_core::{ContextScope, OrchestrationRunId};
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

fn scope() -> ContextScope {
    ContextScope::Run(OrchestrationRunId::from_u128(424242))
}

fn populate(db: &Path, value_bytes: usize) {
    println!("populating one entry with a {value_bytes}-byte value...");
    let populate = Instant::now();
    let mut store = ContextStore::open_database(db).unwrap();
    let value = "x".repeat(value_bytes);
    store.set_entry(scope(), "artifact", &value, None).unwrap();
    println!("populated in {:?}", populate.elapsed());
}

fn measure_child(mode: &str, db: &Path, rounds: usize) -> (Duration, usize) {
    let store = ContextStore::open_database(db).unwrap();
    let (elapsed, bytes) = measure(|| {
        let mut bytes = 0;
        for _ in 0..rounds {
            bytes += if mode == "legacy" {
                store.entry(scope(), "artifact")?.unwrap().value.len()
            } else {
                store
                    .entry_summary(scope(), "artifact")?
                    .map(|entry| entry.version as usize)
                    .unwrap_or(0)
            };
        }
        Ok(bytes)
    });
    assert!(bytes > 0);
    (elapsed / rounds as u32, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let mode = &args[2];
    let db = Path::new(&args[3]);
    let rounds = args[4].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, rounds);
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let value_bytes = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(512 * 1024 * 1024);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.sqlite3");
    populate(&db, value_bytes);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for (mode, rounds) in [("legacy", 2usize), ("optimized", 256usize)] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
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
    println!("implementation,per_probe_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in results {
        println!("{mode},{elapsed:.3},{rss}");
    }
    println!("speedup,{:.1}x", legacy.1 / optimized.1.max(0.000001));
    println!(
        "memory_reduction,{:.1}x",
        legacy.2 as f64 / optimized.2.max(1) as f64
    );
}

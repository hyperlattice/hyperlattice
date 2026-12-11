use hl_core::{ContextScope, ContextUpdateKind, OrchestrationRunId};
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

fn populate(db: &Path, entries: usize, key_bytes: usize) {
    println!("populating {entries} entry events with {key_bytes}-byte keys...");
    let populate = Instant::now();
    let mut store = ContextStore::open_database(db).unwrap();
    store
        .set_brief(scope(), "watch briefs only", &[], &[])
        .unwrap();
    let batch: Vec<(String, String)> = (0..entries)
        .map(|index| {
            let mut key = format!("key-{index:08}-");
            key.push_str(&"k".repeat(key_bytes.saturating_sub(key.len())));
            (key, "x".to_owned())
        })
        .collect();
    store.set_entries(scope(), batch, None).unwrap();
    println!("populated in {:?}", populate.elapsed());
}

fn measure_child(mode: &str, db: &Path, entries: usize, rounds: usize) -> (Duration, usize) {
    let store = ContextStore::open_database(db).unwrap();
    let (elapsed, matches) = measure(|| {
        let mut matches = 0;
        for _ in 0..rounds {
            matches += if mode == "legacy" {
                store
                    .updates_since(scope(), 0, entries + 2)?
                    .iter()
                    .filter(|update| update.kind == ContextUpdateKind::Brief)
                    .count()
            } else {
                store
                    .updates_since_kind(scope(), ContextUpdateKind::Brief, 0, 100)?
                    .len()
            };
        }
        Ok(matches)
    });
    assert_eq!(matches, rounds);
    (elapsed / rounds as u32, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let mode = &args[2];
    let db = Path::new(&args[3]);
    let entries = args[4].parse().unwrap();
    let rounds = args[5].parse().unwrap();
    let (elapsed, rss) = measure_child(mode, db, entries, rounds);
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
        .unwrap_or(1_000_000);
    let key_bytes = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(512);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.sqlite3");
    populate(&db, entries, key_bytes);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for (mode, rounds) in [("legacy", 1usize), ("optimized", 128usize)] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
            .arg(entries.to_string())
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
    println!("implementation,per_scan_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in results {
        println!("{mode},{elapsed:.3},{rss}");
    }
    println!("speedup,{:.1}x", legacy.1 / optimized.1.max(0.000001));
    println!(
        "memory_reduction,{:.1}x",
        legacy.2 as f64 / optimized.2.max(1) as f64
    );
}

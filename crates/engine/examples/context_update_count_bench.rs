use hl_core::{ContextScope, OrchestrationRunId};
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
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<usize>()
        .unwrap()
        * 1024
}

fn scope() -> ContextScope {
    ContextScope::Run(OrchestrationRunId::from_u128(424242))
}

fn key(index: usize) -> String {
    let mut key = format!("shard-{index:05}/");
    while key.len() < 512 {
        key.push_str("artifact-part/");
    }
    key.truncate(512);
    key
}

fn populate(db: &Path, events: usize, unique_keys: usize) {
    println!("populating {events} updates across {unique_keys} keys...");
    let started = Instant::now();
    {
        let _store = ContextStore::open_database(db).unwrap();
    }
    let mut connection = rusqlite::Connection::open(db).unwrap();
    let scope_key = scope().storage_key();
    let keys: Vec<String> = (0..unique_keys).map(key).collect();
    for chunk in 0..events.div_ceil(10_000) {
        let start = chunk * 10_000;
        let end = (start + 10_000).min(events);
        let transaction = connection.transaction().unwrap();
        {
            let mut insert = transaction
                .prepare(
                    "INSERT INTO context_events(scope, kind, key, worker, updated_at)
                     VALUES (?1, 'entry', ?2, NULL, ?3)",
                )
                .unwrap();
            for index in start..end {
                insert
                    .execute(params![
                        scope_key.as_str(),
                        keys[index % unique_keys].as_str(),
                        index as i64
                    ])
                    .unwrap();
            }
        }
        transaction.commit().unwrap();
    }
    connection
        .execute(
            "INSERT OR REPLACE INTO context_latest_events(scope, kind, subject_key, subject_worker, id)
             SELECT scope, kind,
                    CASE WHEN kind = 'entry' THEN COALESCE(key, '') ELSE '' END,
                    CASE WHEN kind IN ('handoff', 'ownership') THEN COALESCE(worker, '') ELSE '' END,
                    MAX(id)
             FROM context_events
             GROUP BY scope, kind,
                      CASE WHEN kind = 'entry' THEN COALESCE(key, '') ELSE '' END,
                      CASE WHEN kind IN ('handoff', 'ownership') THEN COALESCE(worker, '') ELSE '' END",
            [],
        )
        .unwrap();
    println!("populated in {:?}", started.elapsed());
}

fn target_prefixes(unique_keys: usize) -> Vec<String> {
    (0..10)
        .map(|index| format!("shard-{:05}/", (index * 997) % unique_keys))
        .collect()
}

fn target_keys(unique_keys: usize) -> Vec<String> {
    (0..5)
        .map(|index| key((index * 1531 + 7) % unique_keys))
        .collect()
}

fn measure_child(
    mode: &str,
    db: &Path,
    events: usize,
    unique_keys: usize,
    rounds: usize,
) -> (Duration, usize) {
    let store = ContextStore::open_database(db).unwrap();
    let (elapsed, count) = measure(|| {
        let mut count = 0;
        for _ in 0..rounds {
            count += if mode == "legacy" {
                let keys = target_keys(unique_keys);
                let prefixes = target_prefixes(unique_keys);
                store
                    .updates_since(scope(), 0, events)?
                    .iter()
                    .filter(|update| {
                        update.subject.as_deref().is_some_and(|subject| {
                            keys.iter().any(|key| subject == key)
                                || prefixes
                                    .iter()
                                    .any(|prefix| subject.starts_with(prefix.as_str()))
                        })
                    })
                    .count()
            } else {
                store.count_entry_updates_since_keys_and_prefixes(
                    scope(),
                    &target_keys(unique_keys),
                    &target_prefixes(unique_keys),
                    0,
                )? as usize
            };
        }
        Ok(count)
    });
    assert!(count > 0);
    (elapsed / rounds as u32, peak_rss_bytes())
}

fn run_child() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--child") {
        return false;
    }
    let (elapsed, rss) = measure_child(
        &args[2],
        Path::new(&args[3]),
        args[4].parse().unwrap(),
        args[5].parse().unwrap(),
        args[6].parse().unwrap(),
    );
    println!("{:.6},{rss}", elapsed.as_secs_f64() * 1000.0);
    true
}

fn main() {
    if run_child() {
        return;
    }
    let events = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(1_000_000);
    let unique_keys = std::env::args()
        .nth(2)
        .and_then(|value| value.parse().ok())
        .unwrap_or(32_768);
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("context.sqlite3");
    populate(&db, events, unique_keys);

    let exe = std::env::current_exe().unwrap();
    let mut results = Vec::new();
    for (mode, rounds) in [("legacy", 1usize), ("optimized", 256usize)] {
        let output = Command::new(&exe)
            .arg("--child")
            .arg(mode)
            .arg(&db)
            .arg(events.to_string())
            .arg(unique_keys.to_string())
            .arg(rounds.to_string())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let (elapsed, rss) = stdout.lines().last().unwrap().split_once(',').unwrap();
        results.push((
            mode,
            elapsed.parse::<f64>().unwrap(),
            rss.parse::<usize>().unwrap(),
        ));
    }
    println!("implementation,per_scan_ms,peak_process_rss_bytes");
    for (mode, elapsed, rss) in &results {
        println!("{mode},{elapsed:.3},{rss}");
    }
    println!("speedup,{:.1}x", results[0].1 / results[1].1.max(0.000001));
    println!(
        "memory_reduction,{:.1}x",
        results[0].2 as f64 / results[1].2.max(1) as f64
    );
}

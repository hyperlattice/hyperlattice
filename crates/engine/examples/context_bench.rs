//! Manual large-context benchmark comparing the SQLite blackboard with a
//! structured-file blackboard that materializes the full JSON document.
//! Run with `cargo run --release -p hl-engine --example context_bench -- <mode>`.

use hl_core::{ContextScope, OrchestrationRunId};
use hl_engine::context::ContextStore;
use rusqlite::params;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Deserialize)]
struct NaiveContext {
    entries: BTreeMap<String, String>,
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "help".into());
    let root = std::env::args()
        .nth(2)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/hyperlattice-context-bench"));
    let entries = env_usize("CONTEXT_BENCH_ENTRIES", 50_000);
    let value_len = env_usize("CONTEXT_BENCH_VALUE_LEN", 4096);
    let lookups = env_usize("CONTEXT_BENCH_LOOKUPS", 20);
    let handoffs = env_usize("CONTEXT_BENCH_HANDOFFS", 4096);
    let handoff_len = env_usize("CONTEXT_BENCH_HANDOFF_LEN", 147_456);
    let ownership = env_usize("CONTEXT_BENCH_OWNERSHIP", 4096);
    let ownership_len = env_usize("CONTEXT_BENCH_OWNERSHIP_LEN", 147_456);
    let result = match mode.as_str() {
        "seed" => seed(&root, entries, value_len),
        "seed-handoffs" => seed_handoffs(&root, handoffs, handoff_len),
        "seed-ownership" => seed_ownership(&root, ownership, ownership_len),
        "sqlite-write" => sqlite_write(&root, entries, value_len),
        "sqlite-write-batch" => sqlite_write_batch(&root, entries, value_len),
        "sqlite-lookup" => sqlite_lookup(&root, entries, lookups),
        "naive-lookup" => naive_lookup(&root, entries, lookups),
        "sqlite-scan" => sqlite_scan(&root),
        "naive-scan" => naive_scan(&root),
        "sqlite-preamble" => sqlite_preamble(&root),
        "naive-preamble" => naive_preamble(&root),
        "sqlite-handoff-preamble" => sqlite_handoff_preamble(&root),
        "full-handoff-preamble" => full_handoff_preamble(&root),
        "preview-handoff-list" => preview_handoff_list(&root),
        "sqlite-ownership-preamble" => sqlite_ownership_preamble(&root),
        "collect-ownership-preamble" => collect_ownership_preamble(&root),
        "stream-ownership-scan" => stream_ownership_scan(&root),
        "collect-ownership-scan" => collect_ownership_scan(&root),
        "stream-handoff-scan" => stream_handoff_scan(&root),
        "collect-handoff-scan" => collect_handoff_scan(&root),
        "sqlite-list" => sqlite_list(&root),
        "naive-list" => naive_list(&root),
        _ => {
            eprintln!(
                "usage: context_bench seed|seed-handoffs|seed-ownership|sqlite-write|sqlite-write-batch|sqlite-lookup|naive-lookup|sqlite-preamble|naive-preamble|sqlite-handoff-preamble|full-handoff-preamble|preview-handoff-list|sqlite-ownership-preamble|collect-ownership-preamble|stream-ownership-scan|collect-ownership-scan|stream-handoff-scan|collect-handoff-scan|sqlite-scan|naive-scan|sqlite-list|naive-list [dir]"
            );
            std::process::exit(2);
        }
    };
    match result {
        Ok(report) => println!("{report} peak_rss_kib={}", peak_rss_kib()),
        Err(error) => {
            eprintln!("{mode} failed: {error}");
            std::process::exit(1);
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn scope() -> ContextScope {
    ContextScope::Run(OrchestrationRunId::from_u128(424242))
}

fn key(index: usize) -> String {
    format!("contract-{index:08}")
}

fn benchmark_worker(index: usize) -> String {
    hl_core::WorkerId::from_u128(424242 + index as u128).to_string()
}

fn value(len: usize) -> String {
    "x".repeat(len)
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

fn sqlite_db(root: &Path) -> PathBuf {
    root.join("sqlite/context.sqlite3")
}

fn naive_file(root: &Path) -> PathBuf {
    root.join("naive-context.json")
}

fn seed(root: &Path, entries: usize, value_len: usize) -> Result<String, String> {
    let started = Instant::now();
    fs::create_dir_all(root.join("sqlite")).map_err(|error| error.to_string())?;
    let database = sqlite_db(root);
    let database_wal = PathBuf::from(format!("{}-wal", database.display()));
    let database_shm = PathBuf::from(format!("{}-shm", database.display()));
    for path in [database, database_wal, database_shm, naive_file(root)] {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    drop(store);
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO entries(scope, key, value, author_worker, version, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 1, 0)",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        let value = value(value_len);
        let worker = benchmark_worker(0);
        for index in 0..entries {
            insert
                .execute(params![scope, key(index), value, worker])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    drop(connection);

    let output = fs::File::create(naive_file(root)).map_err(|error| error.to_string())?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, output);
    writer
        .write_all(b"{\"entries\":{")
        .map_err(|error| error.to_string())?;
    let value = value(value_len);
    for index in 0..entries {
        if index != 0 {
            writer.write_all(b",").map_err(|error| error.to_string())?;
        }
        write!(writer, "\"{}\":\"{}\"", key(index), value).map_err(|error| error.to_string())?;
    }
    writer
        .write_all(b"}}\n")
        .map_err(|error| error.to_string())?;
    writer.flush().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded entries={entries} value_len={value_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn seed_handoffs(root: &Path, handoffs: usize, summary_len: usize) -> Result<String, String> {
    let started = Instant::now();
    fs::create_dir_all(root.join("sqlite")).map_err(|error| error.to_string())?;
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    drop(store);
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO handoffs(
                    scope, worker, worker_label, summary, summary_preview, changed_files_json, branch,
                    verification_status, open_questions_json, updated_at
                 ) VALUES (?1, ?2, ?5, ?3, substr(?3, 1, 160), '[]', NULL, 'ok', '[]', ?4)
                 ON CONFLICT(scope, worker) DO UPDATE SET
                    worker_label = excluded.worker_label,
                    summary = excluded.summary,
                    summary_preview = excluded.summary_preview,
                    updated_at = excluded.updated_at",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        transaction
            .execute("DELETE FROM handoffs WHERE scope = ?1", params![scope])
            .map_err(|error| error.to_string())?;
        let summary = format!("worker handoff start {}", "x".repeat(summary_len));
        for index in 0..handoffs {
            insert
                .execute(params![
                    scope,
                    benchmark_worker(index + 1),
                    summary,
                    index as i64,
                    format!("worker-{index:08}")
                ])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded handoffs={handoffs} summary_len={summary_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn seed_ownership(root: &Path, workers: usize, glob_len: usize) -> Result<String, String> {
    let started = Instant::now();
    fs::create_dir_all(root.join("sqlite")).map_err(|error| error.to_string())?;
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    drop(store);
    let connection =
        rusqlite::Connection::open(sqlite_db(root)).map_err(|error| error.to_string())?;
    let transaction = connection
        .unchecked_transaction()
        .map_err(|error| error.to_string())?;
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO ownership(
                    scope, worker, worker_label, worktree_path, branch, owned_globs_json,
                    owned_globs_preview_json, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7)
                 ON CONFLICT(scope, worker) DO UPDATE SET
                    worker_label = excluded.worker_label,
                    worktree_path = excluded.worktree_path,
                    owned_globs_json = excluded.owned_globs_json,
                    owned_globs_preview_json = excluded.owned_globs_preview_json,
                    updated_at = excluded.updated_at",
            )
            .map_err(|error| error.to_string())?;
        let scope = scope().storage_key();
        let glob = "x".repeat(glob_len);
        let globs_json = format!("[\"{glob}\"]");
        let globs_preview: String = glob.chars().take(4096).collect();
        for index in 0..workers {
            insert
                .execute(params![
                    scope,
                    format!("00000000-0000-0000-0000-{index:012x}"),
                    format!("worker-{index:08}"),
                    format!("/tmp/worktree-{index:08}"),
                    globs_json,
                    globs_preview,
                    index as i64
                ])
                .map_err(|error| error.to_string())?;
        }
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(format!(
        "seeded ownership={workers} glob_len={glob_len} elapsed_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    ))
}

fn lookup_keys(entries: usize, lookups: usize) -> impl Iterator<Item = String> {
    let stride = (entries / lookups.max(1)).max(1);
    (0..lookups).map(move |index| key((index * stride) % entries))
}

fn sqlite_write(root: &Path, entries: usize, value_len: usize) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let worker = hl_core::WorkerId::from_u128(424242);
    let value = value(value_len);
    let started = Instant::now();
    for index in 0..entries {
        store
            .set_entry(scope(), &format!("write-{index:08}"), &value, Some(&worker))
            .map_err(|error| error.to_string())?;
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_write writes={entries} total_ms={:.3} per_write_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / entries as f64
    ))
}

fn sqlite_write_batch(root: &Path, entries: usize, value_len: usize) -> Result<String, String> {
    let mut store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let worker = hl_core::WorkerId::from_u128(424242);
    let value = value(value_len);
    let started = Instant::now();
    let written = store
        .set_entries(
            scope(),
            (0..entries).map(|index| (format!("batch-{index:08}"), value.clone())),
            Some(&worker),
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_write_batch writes={written} total_ms={:.3} per_write_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / written.max(1) as f64
    ))
}

fn sqlite_lookup(root: &Path, entries: usize, lookups: usize) -> Result<String, String> {
    let started = Instant::now();
    let mut bytes = 0usize;
    let mut digest = Sha256::new();
    for key in lookup_keys(entries, lookups) {
        let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
        let entry = store
            .entry(scope(), &key)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("missing {key}"))?;
        update_digest(&mut digest, entry.value.as_bytes());
        bytes += entry.value.len();
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "sqlite_lookup lookups={lookups} bytes={bytes} hash={hash} total_ms={:.3} per_lookup_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / lookups as f64
    ))
}

fn naive_lookup(root: &Path, entries: usize, lookups: usize) -> Result<String, String> {
    let started = Instant::now();
    let mut bytes = 0usize;
    let mut digest = Sha256::new();
    for key in lookup_keys(entries, lookups) {
        let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
        let context: NaiveContext =
            serde_json::from_slice(&data).map_err(|error| error.to_string())?;
        let value = context
            .entries
            .get(&key)
            .ok_or_else(|| format!("missing {key}"))?;
        update_digest(&mut digest, value.as_bytes());
        bytes += value.len();
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "naive_lookup lookups={lookups} bytes={bytes} hash={hash} total_ms={:.3} per_lookup_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0 / lookups as f64
    ))
}

fn sqlite_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut digest = Sha256::new();
    let (rows, bytes) = store
        .fold_entries(scope(), (0usize, 0usize), |(rows, bytes), entry| {
            update_digest(&mut digest, entry.key.as_bytes());
            update_digest(&mut digest, entry.value.as_bytes());
            (rows + 1, bytes + entry.key.len() + entry.value.len())
        })
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "sqlite_scan rows={rows} bytes={bytes} hash={hash} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn naive_scan(root: &Path) -> Result<String, String> {
    let started = Instant::now();
    let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
    let context: NaiveContext = serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let bytes = context
        .entries
        .iter()
        .map(|(key, value)| {
            update_digest(&mut digest, key.as_bytes());
            update_digest(&mut digest, value.as_bytes());
            key.len() + value.len()
        })
        .sum::<usize>();
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "naive_scan rows={} bytes={bytes} hash={hash} elapsed_ms={:.3}",
        context.entries.len(),
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn sqlite_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..100 {
        bytes += store
            .render_preamble(scope(), 4096)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_preamble renders=100 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 10_000.0
    ))
}

fn naive_preamble(root: &Path) -> Result<String, String> {
    let started = Instant::now();
    let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
    let context: NaiveContext = serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    let mut preamble = String::with_capacity(4096);
    for key in context.entries.keys() {
        if preamble.len() >= 4096 {
            break;
        }
        preamble.push_str(key);
        preamble.push('\n');
    }
    preamble.truncate(4096);
    let elapsed = started.elapsed();
    Ok(format!(
        "naive_preamble renders=1 bytes={} total_ms={:.3} per_render_us={:.3}",
        preamble.len(),
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 1_000_000.0
    ))
}

fn sqlite_handoff_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    let mut digest = Sha256::new();
    for _ in 0..10 {
        for handoff in store
            .handoff_previews(scope(), 3)
            .map_err(|error| error.to_string())?
        {
            let len = handoff.summary_preview.len().min(160);
            update_digest(&mut digest, &handoff.summary_preview.as_bytes()[..len]);
            bytes += len;
        }
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "sqlite_handoff_preamble renders=10 bytes={bytes} hash={hash} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 100_000.0
    ))
}

fn full_handoff_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    let mut digest = Sha256::new();
    for _ in 0..10 {
        let mut handoffs = store.handoffs(scope()).map_err(|error| error.to_string())?;
        handoffs.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then(left.worker.cmp(&right.worker))
        });
        for handoff in handoffs.iter().take(3) {
            let len = handoff.summary.len().min(160);
            update_digest(&mut digest, &handoff.summary.as_bytes()[..len]);
            bytes += len;
        }
    }
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "full_handoff_preamble renders=10 bytes={bytes} hash={hash} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 100_000.0
    ))
}

fn preview_handoff_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..100 {
        bytes += store
            .handoff_previews(scope(), 4096)
            .map_err(|error| error.to_string())?
            .iter()
            .map(|handoff| handoff.summary_preview.len())
            .sum::<usize>();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "preview_handoff_list renders=100 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 10_000.0
    ))
}

fn stream_handoff_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_handoffs(
            scope(),
            usize::MAX,
            (0usize, 0usize),
            |(rows, bytes), handoff| (rows + 1, bytes + handoff.summary.len()),
        )
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_handoff_scan rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn collect_handoff_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let handoffs = store.handoffs(scope()).map_err(|error| error.to_string())?;
    let bytes = handoffs
        .iter()
        .map(|handoff| handoff.summary.len())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_handoff_scan rows={} bytes={bytes} elapsed_ms={:.3}",
        handoffs.len(),
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn sqlite_ownership_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..100 {
        bytes += store
            .render_preamble(scope(), 4096)
            .map_err(|error| error.to_string())?
            .len();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "sqlite_ownership_preamble renders=100 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 10_000.0
    ))
}

fn collect_ownership_preamble(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut bytes = 0usize;
    for _ in 0..10 {
        let ownership = store
            .ownership(scope())
            .map_err(|error| error.to_string())?;
        bytes += ownership
            .iter()
            .take(3)
            .map(|record| record.globs.iter().map(|glob| glob.len()).sum::<usize>())
            .sum::<usize>();
    }
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_ownership_preamble renders=10 bytes={bytes} total_ms={:.3} per_render_us={:.3}",
        elapsed.as_secs_f64() * 1000.0,
        elapsed.as_secs_f64() * 100_000.0
    ))
}

fn stream_ownership_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let (rows, bytes) = store
        .fold_ownership(scope(), (0usize, 0usize), |(rows, bytes), record| {
            (
                rows + 1,
                bytes + record.globs.iter().map(|glob| glob.len()).sum::<usize>(),
            )
        })
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    Ok(format!(
        "stream_ownership_scan rows={rows} bytes={bytes} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn collect_ownership_scan(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let ownership = store
        .ownership(scope())
        .map_err(|error| error.to_string())?;
    let bytes = ownership
        .iter()
        .map(|record| record.globs.iter().map(|glob| glob.len()).sum::<usize>())
        .sum::<usize>();
    let elapsed = started.elapsed();
    Ok(format!(
        "collect_ownership_scan rows={} bytes={bytes} elapsed_ms={:.3}",
        ownership.len(),
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn sqlite_list(root: &Path) -> Result<String, String> {
    let store = ContextStore::open(&root.join("sqlite")).map_err(|error| error.to_string())?;
    let started = Instant::now();
    let mut digest = Sha256::new();
    let (rows, bytes) = store
        .fold_entry_keys(scope(), (0usize, 0usize), |(rows, bytes), key, _version| {
            update_digest(&mut digest, key.as_bytes());
            (rows + 1, bytes + key.len())
        })
        .map_err(|error| error.to_string())?;
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "sqlite_list rows={rows} key_bytes={bytes} hash={hash} elapsed_ms={:.3}",
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn naive_list(root: &Path) -> Result<String, String> {
    let started = Instant::now();
    let data = fs::read(naive_file(root)).map_err(|error| error.to_string())?;
    let context: NaiveContext = serde_json::from_slice(&data).map_err(|error| error.to_string())?;
    let mut digest = Sha256::new();
    let bytes = context
        .entries
        .keys()
        .map(|key| {
            update_digest(&mut digest, key.as_bytes());
            key.len()
        })
        .sum::<usize>();
    let elapsed = started.elapsed();
    let hash = finish_digest(digest);
    Ok(format!(
        "naive_list rows={} key_bytes={bytes} hash={hash} elapsed_ms={:.3}",
        context.entries.len(),
        elapsed.as_secs_f64() * 1000.0
    ))
}

fn peak_rss_kib() -> usize {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmHWM:").map(str::to_owned))
        })
        .and_then(|line| {
            line.split_whitespace()
                .next()
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}
